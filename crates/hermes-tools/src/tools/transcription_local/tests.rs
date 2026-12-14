use super::*;
use serde_json::json;
use std::time::Duration;

fn pin(file: &str, bytes: &[u8]) -> Download {
    Download {
        file: file.to_string().leak(),
        url: "https://huggingface.co/fixture",
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)).leak(),
    }
}

fn host_with(runtimes: &'static [Runtime]) -> Host {
    Host {
        os: "testos",
        arch: "testarch",
        env: Vec::new(),
        pins: Pins {
            runtimes,
            ..Pins::OFFICIAL
        },
    }
}

#[test]
fn engine_needs_an_absolute_binary_with_its_hash_or_an_official_build() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    let mut config = LocalConfig::from_stt(&Value::Null);
    let host = host_with(&[]);

    let err = engine(&layout, &config, &host).unwrap_err();
    assert!(
        err.contains("no official whisper-cli for testos-testarch"),
        "{err}"
    );
    assert!(err.contains("whisper.cpp publishes no build for this host"));
    assert!(err.contains("stt.local.binary_sha256"));
    assert!(no_official_build("macos", "aarch64").contains("xcframework"));

    config.binary = "whisper-cli".into();
    assert!(engine(&layout, &config, &host)
        .unwrap_err()
        .contains("absolute path"));
    let binary = tmp.path().join("whisper-cli");
    config.binary = binary.to_string_lossy().into_owned();
    config.binary_sha256 = "0".repeat(63);
    assert!(engine(&layout, &config, &host)
        .unwrap_err()
        .contains("64 hexadecimal"));
    config.binary_sha256 = "g".repeat(64);
    assert!(engine(&layout, &config, &host)
        .unwrap_err()
        .contains("64 hexadecimal"));
    config.binary_sha256 = "0".repeat(64);
    assert_eq!(
        engine(&layout, &config, &host).unwrap(),
        Engine::User {
            binary,
            sha256: "0".repeat(64)
        }
    );
}

#[test]
fn engine_is_the_official_build_when_no_binary_is_set() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    let config = LocalConfig::from_stt(&Value::Null);
    let runtime: &'static Runtime = Box::leak(Box::new(Runtime {
        os: "testos",
        arch: "testarch",
        ..pins::RUNTIMES[0]
    }));
    let host = host_with(std::slice::from_ref(runtime));
    assert_eq!(
        engine(&layout, &config, &host).unwrap(),
        Engine::Pinned {
            dir: tmp
                .path()
                .join("cache/stt")
                .join(format!("whisper.cpp-{}-testos-testarch", pins::RELEASE_TAG)),
            runtime
        }
    );
}

#[test]
fn nothing_installed_names_the_install_command() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    let binary = tmp.path().join("whisper-cli");
    let stt = json!({"local": {
        "binary": binary.to_string_lossy(),
        "binary_sha256": "0".repeat(64),
        "model": "small"
    }});
    let config = LocalConfig::from_stt(&stt);
    let host = host_with(&[]);
    let err = present(&layout, &config, &host).unwrap_err();
    assert!(
        err.contains("run `reformed stt install --model small`"),
        "{err}"
    );
    assert!(!installed(tmp.path(), &stt));

    // The binary and model alone are not enough while VAD is on.
    std::fs::write(&binary, b"engine").unwrap();
    std::fs::create_dir_all(layout.models_dir()).unwrap();
    std::fs::write(layout.models_dir().join("ggml-small.bin"), b"model").unwrap();
    assert!(present(&layout, &config, &host).is_err());
    std::fs::write(layout.file(&pins::VAD), b"vad").unwrap();
    assert!(present(&layout, &config, &host).is_ok());
    // Presence is all autodetection checks; hashes are checked before a run.
    assert!(installed(tmp.path(), &stt));

    let unknown = LocalConfig::from_stt(&json!({"local": {"model": "huge"}}));
    let err = present(&layout, &unknown, &host).unwrap_err();
    assert_eq!(
        err,
        "stt.local.model \"huge\" is not one of tiny, base, small, medium, large-v3, turbo"
    );
}

#[test]
fn an_official_build_counts_as_present_once_its_folder_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    let runtime: &'static Runtime = Box::leak(Box::new(Runtime {
        os: "testos",
        arch: "testarch",
        ..pins::RUNTIMES[0]
    }));
    let host = host_with(std::slice::from_ref(runtime));
    let config = LocalConfig::from_stt(&json!({"local": {"vad": false}}));
    std::fs::create_dir_all(layout.models_dir()).unwrap();
    std::fs::write(layout.models_dir().join("ggml-base.bin"), b"model").unwrap();
    assert!(present(&layout, &config, &host).is_err());
    std::fs::create_dir_all(layout.runtime_dir(runtime)).unwrap();
    assert!(present(&layout, &config, &host).is_ok());
}

#[test]
fn install_and_transcription_locks_exclude_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    assert!(lock(&layout, false).unwrap_err().contains("cannot open"));
    std::fs::create_dir_all(&layout.root).unwrap();

    let running = lock(&layout, false).unwrap();
    let second = lock(&layout, false).unwrap();
    let err = lock(&layout, true).unwrap_err();
    assert!(
        err.contains("a transcription or another `reformed stt` command"),
        "{err}"
    );
    drop((running, second));

    let installing = lock(&layout, true).unwrap();
    let err = lock(&layout, false).unwrap_err();
    assert!(
        err.contains("is changing the local speech-to-text files"),
        "{err}"
    );
    assert!(lock(&layout, true).is_err());
    drop(installing);
    assert!(lock(&layout, true).is_ok());
}

#[test]
fn files_and_folders_are_checked_before_use() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("whisper-cli");
    let missing = tmp.path().join("missing");
    std::fs::write(&file, b"engine").unwrap();
    let sha = hex::encode(Sha256::digest(b"engine"));

    assert!(check_dir(tmp.path()).is_ok());
    assert!(check_dir(&missing).unwrap_err().starts_with("cannot read"));
    assert!(check_dir(&file).unwrap_err().contains("not a folder"));

    assert!(check_file(&file, Some(6), &sha).is_ok());
    assert!(check_file(&file, None, &sha).is_ok());
    assert!(check_file(&missing, None, &sha)
        .unwrap_err()
        .starts_with("cannot read"));
    assert!(check_file(tmp.path(), None, &sha)
        .unwrap_err()
        .contains("not a regular file"));
    let err = check_file(&file, Some(7), &sha).unwrap_err();
    assert!(err.contains("is 6 bytes, not the pinned 7"), "{err}");
    let err = check_file(&file, Some(6), &"0".repeat(64)).unwrap_err();
    assert!(err.contains(&format!("found {sha}")), "{err}");

    assert_eq!(sha256_of(&mut &b"engine"[..]).unwrap(), sha);
}

#[cfg(unix)]
#[test]
fn links_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("whisper-cli");
    std::fs::write(&file, b"engine").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let sha = hex::encode(Sha256::digest(b"engine"));
    assert!(check_file(&link, None, &sha)
        .unwrap_err()
        .contains("is a link"));
    let dir_link = tmp.path().join("dir-link");
    std::os::unix::fs::symlink(tmp.path(), &dir_link).unwrap();
    assert!(check_dir(&dir_link).unwrap_err().contains("is a link"));
}

#[test]
fn a_runtime_is_verified_member_by_member() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime: &'static Runtime = Box::leak(Box::new(Runtime {
        members: Box::leak(Box::new([pins::Member {
            path: "Release/whisper-cli.exe",
            name: "whisper-cli.exe",
            size: 6,
            sha256: hex::encode(Sha256::digest(b"engine")).leak(),
        }])),
        ..pins::RUNTIMES[0]
    }));
    let dir = tmp.path().join("rt");
    assert!(verify_runtime(&dir, runtime).is_err());
    std::fs::create_dir(&dir).unwrap();
    assert!(verify_runtime(&dir, runtime).is_err());
    std::fs::write(dir.join("whisper-cli.exe"), b"engine").unwrap();
    assert!(verify_runtime(&dir, runtime).is_ok());
    std::fs::write(dir.join("whisper-cli.exe"), b"engin3").unwrap();
    assert!(verify_runtime(&dir, runtime)
        .unwrap_err()
        .contains("does not match its pinned SHA-256"));
}

/// Sets `path`'s modification time back to `time`, as a same-size edit could.
fn set_modified(path: &Path, time: std::time::SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

#[test]
fn a_model_is_hashed_again_only_when_its_stamp_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    std::fs::create_dir_all(layout.models_dir()).unwrap();
    let download = pin("ggml-fixture.bin", b"model bytes");
    let path = layout.file(&download);

    assert!(verify_model(&layout, &download, false).is_err());
    std::fs::write(&path, b"model bytes").unwrap();
    let when = std::fs::metadata(&path).unwrap().modified().unwrap();
    verify_model(&layout, &download, false).unwrap();
    assert!(layout.stamp_path(&download).is_file());

    // Same size, time and file: accepted on the record without hashing, so even a
    // same-size change that kept the time passes until something forces a hash.
    std::fs::write(&path, b"MODEL bytes").unwrap();
    set_modified(&path, when);
    verify_model(&layout, &download, false).unwrap();
    let err = verify_model(&layout, &download, true).unwrap_err();
    assert!(err.contains("does not match its pinned SHA-256"), "{err}");

    // A new modification time forces a hash, which refuses the changed bytes.
    std::fs::write(&path, b"MODEL bytes").unwrap();
    set_modified(&path, when + Duration::from_secs(10));
    assert!(verify_model(&layout, &download, false).is_err());

    // Restored bytes under yet another time hash correctly, and the record follows.
    std::fs::write(&path, b"model bytes").unwrap();
    set_modified(&path, when + Duration::from_secs(20));
    let before = std::fs::read_to_string(layout.stamp_path(&download)).unwrap();
    verify_model(&layout, &download, false).unwrap();
    let after = std::fs::read_to_string(layout.stamp_path(&download)).unwrap();
    assert_ne!(before, after);

    // A different size is a change too.
    std::fs::write(&path, b"model bytes!").unwrap();
    set_modified(&path, when + Duration::from_secs(20));
    assert!(verify_model(&layout, &download, false)
        .unwrap_err()
        .contains("not the pinned 11"));
}

#[test]
fn a_stamp_that_cannot_be_written_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::new(tmp.path());
    let download = pin("ggml-fixture.bin", b"m");
    std::fs::create_dir_all(layout.models_dir()).unwrap();
    std::fs::write(layout.file(&download), b"m").unwrap();
    std::fs::create_dir(layout.stamp_path(&download)).unwrap();
    assert!(record_verified(&layout, &download)
        .unwrap_err()
        .starts_with("cannot write"));
}

#[tokio::test]
async fn the_tool_names_the_install_command_when_nothing_is_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let err = run_tool(
        tmp.path(),
        &json!({"provider": "local"}),
        "clip.wav",
        Some("en"),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ToolError::ExecutionFailed(_)));
    let err = err.to_string();
    // Hosts with an official build are told to install it; others to set their own.
    assert!(
        err.contains("reformed stt install --model base") || err.contains("stt.local.binary"),
        "{err}"
    );
    let err = transcribe(tmp.path(), &Value::Null, Path::new("clip.wav"), None)
        .await
        .unwrap_err();
    assert!(
        err.contains("reformed stt install") || err.contains("stt.local.binary"),
        "{err}"
    );
}

use std::sync::Arc;

use futures::FutureExt as _;
use serde_json::json;

use super::super::{Chat, Conn, Origin, Request};
use super::path::{dropped, home, resolve, resolve_with, split_path_input};
use super::*;

/// Only a local connection with the host-read capability attaches by path; any other is
/// refused before anything is read, with the host methods' refusal.
#[test]
fn only_a_connection_with_host_read_attaches_by_path() {
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = Conn::new(1, outbox, false);
    for (origin, host_read) in [
        (Origin::Remote, false),
        (Origin::Webapp, false),
        (Origin::Local, false),
        (Origin::Remote, true),
        (Origin::Webapp, true),
    ] {
        conn.origin = origin;
        conn.host_read = host_read;
        assert_eq!(
            host_read_only(&conn).unwrap_err(),
            (4030, "not available to this client".to_string()),
            "{origin:?} {host_read}"
        );
    }
    conn.origin = Origin::Local;
    conn.host_read = true;
    assert!(host_read_only(&conn).is_ok());
}

/// An unclosed quote takes the rest as the path; a quoted path that names no file is not
/// walked back to a shorter one, as an unquoted one is; a quoted name resolves, and an empty,
/// directory-shaped or (outside Windows) unparsable `file://` token names nothing (and is not
/// refused).
#[test]
fn path_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    std::fs::write(cwd.join("a"), b"x").unwrap();
    std::fs::write(cwd.join("shot.png"), b"x").unwrap();
    std::fs::create_dir(cwd.join("sub")).unwrap();

    assert_eq!(split_path_input("'a b c"), ("a b c".into(), String::new()));
    assert!(matches!(dropped("'./a b' c", cwd), Ok(None)));
    assert_eq!(
        dropped("./a b c", cwd)
            .ok()
            .flatten()
            .map(|(f, rest)| (f.path, rest)),
        Some((cwd.join("./a"), "b c".into()))
    );
    assert_eq!(
        resolve("'shot.png'", cwd).ok().flatten().map(|f| f.path),
        Some(cwd.join("shot.png"))
    );
    for nothing in [
        "''",
        "shot.png/child",
        "shot.png/.",
        "shot.png/",
        r"shot.png\",
        "sub",
        "sub/..",
    ] {
        assert!(matches!(resolve(nothing, cwd), Ok(None)), "{nothing}");
    }
    // A relative path is checked with the working folder it is taken from, which may be a share.
    assert!(resolve("shot.png", std::path::Path::new("//host/share")).is_err());
    // An unparsable URL is taken as a path; on Windows its `file:` name is a data stream name.
    let unparsable = resolve("file://[", cwd);
    if cfg!(windows) {
        assert!(unparsable.is_err());
    } else {
        assert!(matches!(unparsable, Ok(None)));
    }
    assert_eq!(
        resolve("./sub/../shot.png", cwd)
            .ok()
            .flatten()
            .map(|f| f.path),
        Some(cwd.join("./sub/../shot.png"))
    );
}

/// Relative symlinks resolve; directory-suffixed leaf links and symlink loops return `Ok(None)`.
#[cfg(unix)]
#[test]
fn relative_and_loop_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    std::fs::create_dir(cwd.join("sub")).unwrap();
    std::fs::write(cwd.join("sub/real.png"), b"x").unwrap();
    std::os::unix::fs::symlink("./sub/real.png", cwd.join("rel.png")).unwrap();
    assert_eq!(
        resolve("rel.png", cwd).ok().flatten().map(|f| f.path),
        Some(cwd.join("rel.png"))
    );
    std::os::unix::fs::symlink("sub/real.png/", cwd.join("dir_slash.png")).unwrap();
    assert!(matches!(resolve("dir_slash.png", cwd), Ok(None)));
    std::os::unix::fs::symlink(cwd.join("loop_b.png"), cwd.join("loop_a.png")).unwrap();
    std::os::unix::fs::symlink(cwd.join("loop_a.png"), cwd.join("loop_b.png")).unwrap();
    assert!(matches!(resolve("loop_a.png", cwd), Ok(None)));
}

/// `~/` names the home folder.
#[test]
fn a_tilde_path_is_taken_from_home() {
    let home = home().expect("a home folder");
    let file = tempfile::Builder::new()
        .suffix(".png")
        .tempfile_in(&home)
        .unwrap();
    let name = file.path().file_name().unwrap().to_string_lossy();
    let cwd = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve(&format!("~/{name}"), cwd.path())
            .ok()
            .flatten()
            .map(|f| f.path),
        Some(home.join(&*name))
    );
}

/// A drive-prefixed drop is a path; on Unix `C:` is an ordinary folder name.
#[cfg(unix)]
#[test]
fn a_drive_prefix_starts_a_dropped_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("C:")).unwrap();
    std::fs::write(dir.path().join("C:/d.png"), b"x").unwrap();
    assert_eq!(
        dropped("C:/d.png later", dir.path())
            .ok()
            .flatten()
            .map(|(f, rest)| (f.path, rest)),
        Some((dir.path().join("C:/d.png"), "later".into()))
    );
}

/// A handle that is not a regular file is not read.
#[test]
fn a_folder_is_not_read_as_an_image() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let file = std::fs::File::open(dir.path()).unwrap();
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir.path())
            .unwrap()
    };
    assert_eq!(
        read_image(file).unwrap_err().to_string(),
        "not a regular file"
    );
}

/// An `image.attach` request from a local client for a PNG at `<home>/shot.png`.
fn local_attach(home: &std::path::Path) -> Request {
    std::fs::write(home.join("config.yaml"), "model:\n  default: mock-model\n").unwrap();
    let config = hermes_config::load_config(home.to_str()).unwrap();
    let chat = Arc::new(Chat::new(config));
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = Conn::new(1, outbox, false);
    conn.origin = Origin::Local;
    conn.host_read = true;
    let id = chat.create(&conn)["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let image = home.join("shot.png");
    std::fs::write(
        &image,
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'x'],
    )
    .unwrap();
    let params = json!({"session_id": id, "path": image.display().to_string()})
        .as_object()
        .unwrap()
        .clone();
    Request { chat, conn, params }
}

/// `image.attach` stages the image before it returns, so a `prompt.submit` the connection
/// reads next takes it.
#[tokio::test(flavor = "multi_thread")]
async fn image_attach_answers_in_its_first_poll() {
    let home = tempfile::tempdir().unwrap();
    let reply = attach(local_attach(home.path()))
        .now_or_never()
        .expect("answered at once");
    assert_eq!(reply.unwrap()["count"], 1);
}

/// `image.attach` refuses non-local origins, and a local one without host read, before reading
/// or staging anything.
#[tokio::test(flavor = "multi_thread")]
async fn attach_refuses_non_local_origins() {
    for (origin, host_read) in [
        (Origin::Webapp, true),
        (Origin::Remote, true),
        (Origin::Local, false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut request = local_attach(home.path());
        request.conn.origin = origin;
        request.conn.host_read = host_read;
        let chat = Arc::clone(&request.chat);
        let refused = attach(request)
            .now_or_never()
            .expect("answered at once")
            .unwrap_err();
        assert_eq!(refused.0, 4030, "{origin:?}");
        assert!(chat
            .lock_sessions()
            .values()
            .all(|session| session.images().is_empty()));
    }
}

/// A Webapp client can detach an image staged on its session (for example from
/// `image.attach_bytes`), and cannot touch any unstaged host file.
#[tokio::test(flavor = "multi_thread")]
async fn a_webapp_client_detaches_staged_images_only() {
    let home = tempfile::tempdir().unwrap();
    let request = local_attach(home.path());
    let chat = Arc::clone(&request.chat);
    let id = request.params["session_id"].as_str().unwrap().to_string();
    let host_file = home.path().join("shot.png");
    let staged_reply = attach(request)
        .now_or_never()
        .expect("answered at once")
        .unwrap();
    let staged_path = staged_reply["path"].as_str().unwrap().to_string();

    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = Conn::new(2, outbox, false);
    conn.origin = Origin::Webapp;

    // An unstaged host path is untouched.
    let params = json!({"session_id": id, "path": host_file.display().to_string()})
        .as_object()
        .unwrap()
        .clone();
    let reply = detach(Request {
        chat: Arc::clone(&chat),
        conn: conn.clone(),
        params,
    })
    .now_or_never()
    .expect("answered at once")
    .unwrap();
    assert_eq!(reply, json!({"detached": false, "count": 1}));
    assert!(host_file.exists());

    // The session's staged copy is removed.
    let params = json!({"session_id": id, "path": staged_path})
        .as_object()
        .unwrap()
        .clone();
    let reply = detach(Request { chat, conn, params })
        .now_or_never()
        .expect("answered at once")
        .unwrap();
    assert_eq!(reply, json!({"detached": true, "count": 0}));
    assert!(!std::path::Path::new(&staged_path).exists());
}

/// A staging folder that cannot be made is a write failure (5027), and nothing is staged.
#[tokio::test(flavor = "multi_thread")]
async fn an_unwritable_staging_folder_is_5027() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("images"), b"not a folder").unwrap();
    let request = local_attach(home.path());
    let chat = Arc::clone(&request.chat);
    let refused = attach(request)
        .now_or_never()
        .expect("answered at once")
        .unwrap_err();
    assert_eq!(refused.0, IMAGE_WRITE_FAILED, "{}", refused.1);
    assert!(chat
        .lock_sessions()
        .values()
        .all(|session| session.images().is_empty()));
}

/// Replacing an already-validated ancestor directory with a symlink to a refused path after
/// resolution must not redirect the read to the forbidden target (S8).
#[cfg(unix)]
#[test]
fn ancestor_swap_after_resolve_does_not_read_redirected_target() {
    let dir = tempfile::tempdir().unwrap();
    let ok_dir = dir.path().join("ok");
    let nul_dir = dir.path().join("NUL");
    std::fs::create_dir(&ok_dir).unwrap();
    std::fs::create_dir(&nul_dir).unwrap();
    let safe_bytes = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'O', b'K'];
    let bad_bytes = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'N', b'O'];
    let shot = ok_dir.join("shot.png");
    std::fs::write(&shot, safe_bytes).unwrap();
    std::fs::write(nul_dir.join("shot.png"), bad_bytes).unwrap();

    let found = resolve(shot.to_str().unwrap(), dir.path())
        .unwrap()
        .unwrap();
    std::fs::rename(&ok_dir, dir.path().join("ok_old")).unwrap();
    std::os::unix::fs::symlink(&nul_dir, &ok_dir).unwrap();

    let bytes = read_image(found.file).unwrap();
    assert_eq!(bytes, safe_bytes, "read followed swapped ancestor link");
}

#[cfg(unix)]
fn setup_ancestor_race(
    work: &std::path::Path,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    [u8; 10],
) {
    let ok_dir = work.join("ok");
    let nul_dir = work.join("NUL");
    let safe = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'O', b'K'];
    let forbidden = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'N', b'O'];
    std::fs::create_dir_all(ok_dir.join("sub")).unwrap();
    std::fs::create_dir_all(nul_dir.join("sub")).unwrap();
    let shot = ok_dir.join("sub").join("shot.png");
    std::fs::write(&shot, safe).unwrap();
    std::fs::write(nul_dir.join("sub").join("shot.png"), forbidden).unwrap();
    (ok_dir, nul_dir, shot, safe)
}

/// Racing an ancestor swap (`ok` <-> symlink to `NUL`) during `attach` never stages redirected
/// bytes (S8).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_ancestor_swap_never_stages_refused_target() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let home = tempfile::tempdir().unwrap();
    let request = local_attach(home.path());
    let chat = Arc::clone(&request.chat);
    let id = request.params["session_id"].as_str().unwrap().to_string();
    let work = tempfile::tempdir().unwrap();
    let (ok_dir, nul_dir, shot, safe) = setup_ancestor_race(work.path());
    let stop = Arc::new(AtomicBool::new(false));
    let (flag, s_ok, s_bak, s_nul) = (
        Arc::clone(&stop),
        ok_dir,
        work.path().join("ok_bak"),
        nul_dir,
    );
    let racer = std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            if std::fs::rename(&s_ok, &s_bak).is_ok() {
                let _ = std::os::unix::fs::symlink(&s_nul, &s_ok);
                let _ = std::fs::remove_file(&s_ok);
                let _ = std::fs::rename(&s_bak, &s_ok);
            }
        }
    });
    let params = json!({"session_id": id, "path": shot.display().to_string()})
        .as_object()
        .unwrap()
        .clone();
    for _ in 0..60 {
        if let Ok(reply) = attach_now(&chat, &params) {
            let staged = std::path::PathBuf::from(reply["path"].as_str().unwrap());
            assert_eq!(std::fs::read(&staged).unwrap(), safe);
            let _ = std::fs::remove_file(&staged);
            chat.lock_sessions()
                .values()
                .for_each(|s| s.images().clear());
        }
    }
    stop.store(true, Ordering::Relaxed);
    racer.join().unwrap();
}

/// Fills `session` to `MAX_STAGED_IMAGES` and replaces image 0's staged file with a folder.
fn fill_session_with_blocked_first(
    home: &std::path::Path,
    chat: &Chat,
    id: &str,
) -> (Arc<super::super::LiveSession>, std::path::PathBuf) {
    let session = chat.lock_sessions().get(id).cloned().unwrap();
    let png_bytes = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'x'];
    let images_dir = home.join("images");
    for _ in 0..MAX_STAGED_IMAGES {
        let staged = stage_image_bytes(&images_dir, &png_bytes).unwrap();
        session.stage_image(staged).unwrap();
    }
    let first = session.images()[0].path.clone();
    std::fs::remove_file(&first).unwrap();
    std::fs::create_dir(&first).unwrap();
    (session, first)
}

/// A failing `image.detach` at session capacity must never free a slot for a concurrent attach or
/// reorder the session's image queue (S9).
#[tokio::test(flavor = "multi_thread")]
async fn failing_detach_at_capacity_keeps_queue_order_and_cap() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let home = tempfile::tempdir().unwrap();
    let request = local_attach(home.path());
    let chat = Arc::clone(&request.chat);
    let id = request.params["session_id"].as_str().unwrap().to_string();
    let (session, first_path) = fill_session_with_blocked_first(home.path(), &chat, &id);

    let stop = Arc::new(AtomicBool::new(false));
    let (racing_session, racing_stop) = (Arc::clone(&session), Arc::clone(&stop));
    let raced_over_cap = std::thread::spawn(move || {
        while !racing_stop.load(Ordering::Relaxed) {
            let probe = crate::attach::StagedImage {
                path: std::path::PathBuf::from("probe.png"),
                mime: "image/png",
                bytes: 1,
            };
            if racing_session.stage_image(probe).is_ok() {
                return true;
            }
        }
        false
    });

    let params = json!({"session_id": id, "path": first_path.display().to_string()})
        .as_object()
        .unwrap()
        .clone();
    for _ in 0..80 {
        let err = detach_now(&chat, &params).unwrap_err();
        assert_eq!(err.0, IMAGE_WRITE_FAILED, "{}", err.1);
        let queued = session.images();
        assert_eq!(queued.len(), MAX_STAGED_IMAGES);
        assert_eq!(queued[0].path, first_path, "queue order changed");
    }
    stop.store(true, Ordering::Relaxed);
    assert!(
        !raced_over_cap.join().unwrap(),
        "concurrent attach took slot"
    );
    std::fs::remove_dir(&first_path).unwrap();
}

/// The leaf is opened only when it is a regular file: a FIFO (standing in for a device, whose
/// open can act) or a symlink is never opened, and the walk refuses or follows it as before.
#[cfg(unix)]
#[test]
fn only_a_regular_leaf_is_opened() {
    use std::ffi::OsStr;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("shot.png"), b"png").unwrap();
    let fifo = std::ffi::CString::new(dir.path().join("pipe.png").display().to_string()).unwrap();
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    std::os::unix::fs::symlink("shot.png", dir.path().join("link.png")).unwrap();
    let fd = std::os::fd::OwnedFd::from(std::fs::File::open(dir.path()).unwrap());
    assert!(path::open_leaf_at(&fd, OsStr::new("shot.png")).is_ok());
    assert!(path::open_leaf_at(&fd, OsStr::new("pipe.png")).is_err());
    assert!(path::open_leaf_at(&fd, OsStr::new("link.png")).is_err());
}

/// The names Windows reads as others are known on every platform: a data stream, and a trailing
/// dot or space, which Win32 strips.
#[test]
fn names_windows_reads_as_others_are_known() {
    for name in ["shot.png:hidden.png", "a.", "a ", "shot.png.", "..."] {
        assert!(path::ambiguous_name(std::ffi::OsStr::new(name)), "{name}");
    }
    for name in ["shot.png", ".tmp", "a.b", " a"] {
        assert!(!path::ambiguous_name(std::ffi::OsStr::new(name)), "{name}");
    }
}

#[test]
fn session_and_path_rejects_missing_or_non_string_session_id() {
    let empty = serde_json::Map::new();
    assert_eq!(
        session_and_path(&empty).unwrap_err(),
        (INVALID_PARAMS, "session_id must be a string".to_string())
    );
    let non_string = json!({"session_id": 42, "path": "shot.png"})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        session_and_path(&non_string).unwrap_err(),
        (INVALID_PARAMS, "session_id must be a string".to_string())
    );
}

/// Normal desktop/project image paths (including look-alike names and `.hermes/images`) stay
/// allowed with zero false positives.
#[test]
fn sensitive_policy_allows_normal_image_paths() {
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    let hermes_home = dir.path().join("gateway_home");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    let policy = SensitivePolicy::new(std::slice::from_ref(&home_dir), Some(&hermes_home)).unwrap();
    for rel in [
        "Desktop/shot.png",
        "Documents/screenshots/report.jpg",
        "Downloads/avatar.webp",
        "Pictures/env_chart.png",
        "Pictures/ssh_architecture.png",
        "Pictures/aws_diagram.png",
        "Pictures/credentials_flow.png",
        "Pictures/key_layout.png",
        "Pictures/pem_guide.png",
        "projects/app/auth/logo.png",
        ".hermes/images/staged.png",
        ".hermes/attachments/clip.png",
        "AppData/Local/Temp/shot.png",
    ] {
        let candidate = home_dir.join(rel);
        std::fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        std::fs::write(&candidate, b"png").unwrap();
        assert!(
            resolve_with(candidate.to_str().unwrap(), dir.path(), &policy)
                .unwrap()
                .is_some(),
            "{rel}"
        );
    }
    let trailing = format!(
        "{} compare with ~/.ssh/id_rsa",
        home_dir.join("Desktop/shot.png").display()
    );
    let (_, rest) = path::dropped_with(&trailing, dir.path(), &policy)
        .unwrap()
        .expect("dropped path allowed");
    assert_eq!(rest, "compare with ~/.ssh/id_rsa");
}

const REFUSED_SENSITIVE_PATHS: &[&str] = &[
    ".ssh/id_rsa",
    ".ssh/shot.png",
    ".SSH/SHOT.PNG",
    ".aws/credentials",
    ".Aws/shot.png",
    ".gnupg/secring.gpg",
    ".GNUPG/shot.png",
    ".kube/config",
    ".docker/config.json",
    ".azure/accessTokens.json",
    ".config/gh/hosts.yml",
    ".Config/GH/shot.png",
    ".config/gcloud/credentials.db",
    ".local/share/keyrings/login.keyring",
    ".password-store/work.gpg",
    ".mozilla/firefox/profile/shot.png",
    "Library/Keychains/login.keychain-db",
    "Library/Application Support/Google/Chrome/shot.png",
    "AppData/Roaming/Microsoft/Credentials/blob.png",
    "APPDATA/ROAMING/MICROSOFT/PROTECT/key.png",
    "AppData/Roaming/Microsoft/Crypto/rsa.png",
    "AppData/Roaming/Microsoft/Vault/vault.png",
    "AppData/Roaming/gnupg/secring.png",
    "AppData/Roaming/gh/hosts.yml",
    "AppData/Local/Microsoft/Credentials/cred.png",
    "AppData/Local/Google/Chrome/User Data/shot.png",
    ".hermes/.env",
    ".hermes/auth/tokens.json",
    ".hermes/auth/shot.png",
    ".HERMES/AUTH/shot.png",
    ".hermes/profiles/work/auth/shot.png",
    ".hermes/mcp-tokens/token.png",
    ".hermes/vault/vault.png",
    ".hermes/skills/.hub/cache.png",
    ".reformed-agent/auth/shot.png",
    ".env",
    ".ENV",
    ".env.local",
    ".Env.Production",
    ".env.png",
    ".env/shot.png",
    ".envrc",
    ".op.env",
    ".netrc",
    ".NetRc",
    "_netrc",
    "_NETRC",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".git-credentials",
    ".dockercfg",
    "credentials.json",
    "Credentials.JSON",
    "id_rsa",
    "ID_RSA",
    "id_ed25519",
    "Id_Ed25519",
    "id_ecdsa",
    "id_dsa",
    "authorized_keys",
    "auth.json",
    "mcp_auth.json",
    "hub_token",
    "vault.json.enc",
    "session-token",
    "secrets.json",
    "service_account.json",
    "server.pem",
    "CERT.PEM",
    "private.key",
    "tls.KEY",
    "client.p12",
    "bundle.pfx",
    "passwords.kdbx",
    "store.jks",
    "app.keystore",
    "putty.ppk",
    ".pem",
];

/// Sensitive credential directories, agent secret stores, filenames, extensions, and mixed-case
/// variants are refused before opening.
#[test]
fn sensitive_policy_refuses_credential_dirs_files_extensions_and_case_variants() {
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    let hermes_home = dir.path().join("custom_agent");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&hermes_home).unwrap();
    let policy = SensitivePolicy::new(std::slice::from_ref(&home_dir), Some(&hermes_home)).unwrap();

    for rel in REFUSED_SENSITIVE_PATHS {
        let candidate = home_dir.join(rel);
        assert_eq!(
            resolve_with(candidate.to_str().unwrap(), dir.path(), &policy).err(),
            Some(Refused::SensitivePath),
            "{rel}"
        );
    }

    // Active custom gateway home secret stores are refused even when not named `.hermes`.
    let custom_auth = hermes_home.join("auth").join("shot.png");
    assert_eq!(
        resolve_with(custom_auth.to_str().unwrap(), dir.path(), &policy).err(),
        Some(Refused::SensitivePath)
    );
}

/// Unknown user home, relative user/gateway home roots, and relative candidate paths fail closed;
/// `fold_parts` drops leading `.` rather than treating it as a root.
#[test]
fn fail_closed_unknown_home_and_relative_paths() {
    assert_eq!(
        SensitivePolicy::new(&[], None).err(),
        Some(Refused::UnknownHome)
    );
    assert_eq!(
        SensitivePolicy::new(&[std::path::PathBuf::from("relative/home")], None).err(),
        Some(Refused::UnknownHome)
    );
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(&home_dir).unwrap();
    assert_eq!(
        SensitivePolicy::new(
            std::slice::from_ref(&home_dir),
            Some(std::path::Path::new("relative_hermes")),
        )
        .err(),
        Some(Refused::UnknownHome)
    );
    assert_eq!(
        fold_parts(std::path::Path::new("./sub/../shot.png")),
        (
            vec!["sub".to_string(), "shot.png".to_string()],
            vec!["shot.png".to_string()],
            0,
        )
    );
    let policy = SensitivePolicy::new(&[home_dir], None).unwrap();
    assert_eq!(
        policy.check_path(std::path::Path::new("relative/shot.png")),
        Err(Refused::UnknownHome)
    );
    assert_eq!(
        resolve_with("shot.png", std::path::Path::new("relative_cwd"), &policy).err(),
        Some(Refused::UnknownHome)
    );
}

/// Home-relative secrets respect exact component boundaries, handle non-existent homes lexically,
/// and protect canonicalized symlinked home directories.
#[test]
fn home_relative_secrets_respect_boundaries_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let home_dir = dir.path().join("home");
    let sibling = dir.path().join("home2");
    let absent_home = dir.path().join("absent_home");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    let policy = SensitivePolicy::new(&[home_dir.clone(), absent_home.clone()], None).unwrap();

    for rel in [
        ".bashrc",
        ".bash_profile",
        ".zshrc",
        ".zprofile",
        ".profile",
        ".gitconfig",
        ".bash_history",
        ".zsh_history",
        ".config/git/config",
        ".honcho/config.json",
        ".hindsight/config.json",
        ".hindsight/profiles/work.png",
    ] {
        assert_eq!(
            policy.check_path(&home_dir.join(rel)),
            Err(Refused::SensitivePath),
            "{rel}"
        );
    }
    assert_eq!(
        policy.check_path(&absent_home.join(".bashrc")),
        Err(Refused::SensitivePath)
    );
    // Component-exact home prefix: sibling `home2` does not falsely inherit `home` rules.
    assert!(policy.check_path(&sibling.join(".gitconfig")).is_ok());

    // Canonicalized symlinked home protects the real target directory as well.
    let link_home = dir.path().join("home_link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&home_dir, &link_home).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&home_dir, &link_home).unwrap();
    let link_policy = SensitivePolicy::new(&[link_home], None).unwrap();
    assert_eq!(
        link_policy.check_path(&home_dir.join(".gitconfig")),
        Err(Refused::SensitivePath)
    );
}

/// Nested `..` traversal, traversal through sensitive dirs, root clamping, and `file://` URLs
/// (including percent-encoded `.ssh`) are refused before opening.
#[test]
fn nested_traversal_and_file_urls_to_sensitive_paths_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let policy = SensitivePolicy::new(&[dir.path().to_path_buf()], None).unwrap();
    let sub = dir.path().join("Pictures");
    std::fs::create_dir_all(&sub).unwrap();

    for raw in [
        "Pictures/../.ssh/shot.png",
        ".ssh/../Pictures/shot.png",
        ".config/other/../gh/shot.png",
        "Pictures/../.env",
        "Pictures/../.gitconfig",
        "../../../../../../../../.ssh/id_rsa",
    ] {
        assert_eq!(
            resolve_with(raw, dir.path(), &policy).err(),
            Some(Refused::SensitivePath),
            "{raw}"
        );
    }

    let ssh_url = url::Url::from_file_path(dir.path().join(".ssh/id_rsa"))
        .unwrap()
        .to_string()
        .replace(".ssh", "%2essh");
    assert_eq!(
        resolve_with(&ssh_url, dir.path(), &policy).err(),
        Some(Refused::SensitivePath)
    );
}

/// Symlinks to sensitive files, relative `..` links to `.env`, and split-component directory
/// links (`.config` + `gh/...`) are refused on Unix before opening the target.
#[cfg(unix)]
#[test]
fn unix_symlinks_cannot_smuggle_sensitive_paths() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let policy = SensitivePolicy::new(&[cwd.to_path_buf()], None).unwrap();
    std::fs::create_dir_all(cwd.join(".ssh")).unwrap();
    std::fs::create_dir_all(cwd.join(".config/gh")).unwrap();
    std::fs::create_dir_all(cwd.join("sub")).unwrap();
    std::fs::write(cwd.join(".ssh/shot.png"), b"png").unwrap();
    std::fs::write(cwd.join(".env"), b"SECRET=1").unwrap();
    std::fs::write(cwd.join(".config/gh/shot.png"), b"png").unwrap();
    std::fs::write(cwd.join(".gitconfig"), b"[user]\n").unwrap();

    std::os::unix::fs::symlink(cwd.join(".ssh/shot.png"), cwd.join("abs_ssh.png")).unwrap();
    std::os::unix::fs::symlink("../.env", cwd.join("sub/rel_env.png")).unwrap();
    std::os::unix::fs::symlink(cwd.join(".config"), cwd.join("cfg_link")).unwrap();
    std::os::unix::fs::symlink(cwd.join(".gitconfig"), cwd.join("home_git.png")).unwrap();

    for raw in [
        "abs_ssh.png",
        "sub/rel_env.png",
        "cfg_link/gh/shot.png",
        "home_git.png",
    ] {
        assert_eq!(
            resolve_with(raw, cwd, &policy).err(),
            Some(Refused::SensitivePath),
            "{raw}"
        );
    }

    // OS-account fallback resolves the current UID's absolute home and returns `None` for an
    // unallocated UID so stripped Unix environments stay protected without breaking `~/...`.
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let uid = unsafe { libc::geteuid() };
    assert!(os_home_for_uid(uid).is_some_and(|p| p.is_absolute()));
    assert_eq!(os_home_for_uid(999_999_999), None);
}

/// Symlinks and junctions are refused on Windows before opening sensitive targets.
#[cfg(windows)]
#[test]
fn windows_links_and_junctions_cannot_smuggle_sensitive_paths() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let policy = SensitivePolicy::new(&[cwd.to_path_buf()], None).unwrap();
    std::fs::create_dir_all(cwd.join(".ssh")).unwrap();
    std::fs::create_dir_all(cwd.join(r".config\gh")).unwrap();
    std::fs::create_dir_all(cwd.join("sub")).unwrap();
    std::fs::write(cwd.join(r".ssh\shot.png"), b"png").unwrap();
    std::fs::write(cwd.join(".env"), b"SECRET=1").unwrap();
    std::fs::write(cwd.join(r".config\gh\shot.png"), b"png").unwrap();
    std::fs::write(cwd.join(".gitconfig"), b"[user]\n").unwrap();

    std::os::windows::fs::symlink_file(cwd.join(r".ssh\shot.png"), cwd.join("abs_ssh.png"))
        .unwrap();
    std::os::windows::fs::symlink_file(r"..\.env", cwd.join(r"sub\rel_env.png")).unwrap();
    std::os::windows::fs::symlink_file(cwd.join(".gitconfig"), cwd.join("home_git.png")).unwrap();
    let junc = cwd.join("cfg_junc");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junc)
        .arg(cwd.join(".config"))
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");

    for raw in [
        "abs_ssh.png",
        r"sub\rel_env.png",
        r"cfg_junc\gh\shot.png",
        "home_git.png",
    ] {
        assert_eq!(
            resolve_with(raw, cwd, &policy).err(),
            Some(Refused::SensitivePath),
            "{raw}"
        );
    }
}

/// A `subst` drive mapped onto a sensitive directory and a non-filesystem handle are refused on
/// Windows before reading any bytes.
#[cfg(windows)]
#[test]
fn windows_subst_roots_and_non_fs_handles_are_refused() {
    use std::os::windows::io::{FromRawHandle as _, IntoRawHandle as _};

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let policy = SensitivePolicy::new(&[cwd.to_path_buf()], None).unwrap();
    std::fs::create_dir_all(cwd.join(".ssh")).unwrap();
    std::fs::write(cwd.join(r".ssh\shot.png"), b"png").unwrap();

    struct SubstGuard(String);
    impl Drop for SubstGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("subst")
                .args([self.0.as_str(), "/D"])
                .status();
        }
    }
    let drive = ('M'..='Z')
        .rev()
        .map(|letter| format!("{letter}:"))
        .find(|d| {
            std::process::Command::new("subst")
                .arg(d)
                .arg(cwd.join(".ssh"))
                .status()
                .is_ok_and(|s| s.success())
        })
        .expect("no free drive letter");
    let _guard = SubstGuard(drive.clone());
    assert_eq!(
        resolve_with(&format!(r"{drive}\shot.png"), cwd, &policy).err(),
        Some(Refused::SensitivePath)
    );

    let (reader, _writer) = std::io::pipe().unwrap();
    // SAFETY: `reader` transfers unique ownership of its raw handle to `File`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let pipe = unsafe { std::fs::File::from_raw_handle(reader.into_raw_handle()) };
    assert_eq!(
        path::check_handle_path(&pipe, &policy),
        Err(Refused::UnknownHome)
    );
}

/// End-to-end `attach_now` refuses sensitive files with a clear, non-leaking diagnostic, and
/// `refusal_error` maps every refusal kind cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn attach_refuses_sensitive_paths_without_leaking_secret_paths() {
    let home = tempfile::tempdir().unwrap();
    let request = local_attach(home.path());
    let chat = Arc::clone(&request.chat);
    let id = request.params["session_id"].as_str().unwrap().to_string();
    let png_bytes = [
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, b'S', b'E', b'C',
    ];

    let ssh_secret = home.path().join(".ssh").join("secret_token.png");
    let auth_secret = home.path().join("auth").join("vault_shot.png");
    for file in [&ssh_secret, &auth_secret] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, png_bytes).unwrap();
        let params = json!({"session_id": id, "path": file.display().to_string()})
            .as_object()
            .unwrap()
            .clone();
        let (code, message) = attach_now(&chat, &params).unwrap_err();
        assert_eq!(code, IMAGE_UNSUPPORTED);
        assert!(message.starts_with("image path refused:"), "{message}");
        assert!(!message.contains("secret_token"), "{message}");
        assert!(!message.contains("vault_shot"), "{message}");
        assert!(!message.contains(".ssh"), "{message}");
        assert!(!message.contains("SEC"), "{message}");
    }
    assert!(chat
        .lock_sessions()
        .values()
        .all(|session| session.images().is_empty()));

    let (code, msg) = refusal_error(Refused::UnknownHome);
    assert_eq!(code, IMAGE_UNSUPPORTED);
    assert!(msg.starts_with("image path refused:"), "{msg}");
    assert!(msg.contains("home directory"), "{msg}");
    let (code, msg) = refusal_error(Refused::UnsafePath("NUL.png".into()));
    assert_eq!(code, IMAGE_UNSUPPORTED);
    assert!(msg.contains("NUL.png"), "{msg}");
}

use std::collections::BTreeSet;
use std::ffi::OsString;

use super::*;
use crate::multiplex::{
    child_env, dotenv_keys, input_closed, is_ready_line, ready_line, CHILD_ENV_ALLOW,
    SUPERVISOR_TOKEN_VAR,
};

fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect()
}

fn strings(env: Vec<(OsString, OsString)>) -> Vec<(String, String)> {
    env.into_iter()
        .map(|(key, value)| (key.into_string().unwrap(), value.into_string().unwrap()))
        .collect()
}

#[test]
fn a_child_keeps_only_allowed_variables_and_gets_its_home_and_token() {
    let mut launch: Vec<(String, String)> = CHILD_ENV_ALLOW
        .iter()
        .map(|key| (key.to_string(), format!("{key}-value")))
        .collect();
    launch.extend([
        ("OPENAI_API_KEY".to_string(), "launch-secret".to_string()),
        ("path".to_string(), "lower-case-path".to_string()),
        ("HERMES_HOME".to_string(), "/launch/home".to_string()),
        (SUPERVISOR_TOKEN_VAR.to_string(), "stale".to_string()),
    ]);
    let pairs: Vec<(&str, &str)> = launch.iter().map(|(k, v)| (&**k, &**v)).collect();
    let home = Path::new("/root/profiles/work");

    let kept = strings(child_env(env(&pairs), &BTreeSet::new(), home, "tok"));

    let mut expected: Vec<(String, String)> = launch[..CHILD_ENV_ALLOW.len()].to_vec();
    expected.push(("path".into(), "lower-case-path".into()));
    expected.push(("HERMES_HOME".into(), home.to_string_lossy().into_owned()));
    expected.push((SUPERVISOR_TOKEN_VAR.into(), "tok".into()));
    assert_eq!(kept, expected);
}

#[test]
fn a_child_keeps_the_managed_directory_unless_the_default_profile_set_it() {
    let current = || env(&[("HERMES_MANAGED_DIR", "managed")]);
    let home = Path::new("work");
    let kept = strings(child_env(current(), &BTreeSet::new(), home, "t"));
    let directory = ("HERMES_MANAGED_DIR".to_string(), "managed".to_string());
    assert!(kept.contains(&directory));
    let root_keys = BTreeSet::from(["hermes_managed_dir".into()]);
    assert!(!strings(child_env(current(), &root_keys, home, "t")).contains(&directory));
}

#[test]
fn what_the_default_profiles_env_sets_and_proxy_credentials_never_pass() {
    let proxy_with_creds = format!("http://{}@proxy:3128", "proxy-user");
    let launch = env(&[
        ("TZ", "from-default-env"),
        ("LANG", "en_AU.UTF-8"),
        ("TMPDIR", "/tmp/user@host"),
        ("HTTPS_PROXY", &proxy_with_creds),
        ("http_proxy", "user@proxy:3128"),
        ("ALL_PROXY", "socks5://proxy:1080/with@path"),
        ("NO_PROXY", "localhost,127.0.0.1"),
    ]);
    let root_keys = BTreeSet::from(["TZ".to_string()]);

    let kept = strings(child_env(launch, &root_keys, Path::new("/h"), "t"));

    let names: Vec<&str> = kept.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        names,
        [
            "LANG",
            "TMPDIR",
            "ALL_PROXY",
            "NO_PROXY",
            "HERMES_HOME",
            SUPERVISOR_TOKEN_VAR
        ]
    );
    // Case-insensitive filtering of default `.env` keys (matches Windows env semantics).
    let mixed = vec![
        (OsString::from("TZ"), OsString::from("UTC")),
        (OsString::from("lang"), OsString::from("en_AU.UTF-8")),
    ];
    let root_mixed = BTreeSet::from(["tz".to_string(), "LANG".to_string()]);
    let kept_mixed = strings(child_env(mixed, &root_mixed, Path::new("/h"), "t"));
    assert_eq!(
        kept_mixed
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>(),
        ["HERMES_HOME", SUPERVISOR_TOKEN_VAR]
    );
}

#[test]
fn dotenv_keys_names_what_a_env_file_sets() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(dotenv_keys(tmp.path()).is_empty());
    fs::write(
        tmp.path().join(".env"),
        "# comment\nexport TZ=UTC\nSECRET=\"x\"\nnot an assignment\n",
    )
    .unwrap();
    assert_eq!(
        dotenv_keys(tmp.path()),
        BTreeSet::from(["SECRET".to_string(), "TZ".to_string()])
    );
}

#[test]
fn only_the_ready_line_with_the_childs_token_counts() {
    let line = ready_line("abc");
    assert_eq!(line, r#"{"ready":true,"token":"abc"}"#);
    assert!(is_ready_line(&line, "abc"));
    assert!(!is_ready_line(&line, "abd"));
    assert!(!is_ready_line(r#"{"ready":false,"token":"abc"}"#, "abc"));
    assert!(!is_ready_line(r#"{"token":"abc"}"#, "abc"));
    assert!(!is_ready_line(
        "Gateway is ready. Press Ctrl+C to stop.",
        "abc"
    ));
}

#[tokio::test]
async fn input_closed_resolves_once_its_input_ends() {
    use std::io::Write;
    let (input, mut supervisor) = std::io::pipe().unwrap();
    let mut closed = std::pin::pin!(input_closed(input));
    supervisor.write_all(b"still here\n").unwrap();
    assert!(futures::poll!(closed.as_mut()).is_pending());
    drop(supervisor);
    tokio::time::timeout(std::time::Duration::from_secs(5), closed)
        .await
        .expect("closed input ends the wait");
}

//! A supervised child gateway: the environment it starts with, the command that starts it, and
//! the line it prints on its stdout once it is ready.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;

use hermes_config::dotenv_assignment;

/// Set only in a supervised child gateway, to a value random for each supervisor start. It marks
/// the process supervised and must appear in its readiness line. Tool subprocesses never inherit
/// it (`hermes_core::subprocess_env::SUBPROCESS_ALWAYS_STRIP_KEYS`).
pub const SUPERVISOR_TOKEN_VAR: &str = "REFORMED_SUPERVISOR_TOKEN";

/// The variables a child keeps from the supervisor's environment, matched without regard to case;
/// a child starts with every other variable cleared. None of them holds a profile's secret: the
/// child loads its own `.env` and administrator-managed settings itself.
///
/// `HOME` and `USERPROFILE` name the user's folder, which git, ssh and the terminal tool read; the
/// child runs as the same user, so they open nothing it could not already read. Proxy variables
/// are kept only without a user name or password in them (see [`child_env`]).
pub const CHILD_ENV_ALLOW: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "RUST_LOG",
    "HERMES_MANAGED_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    // Windows
    "SystemRoot",
    "SystemDrive",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "PATHEXT",
    "ComSpec",
];

/// The environment for the child serving `home`, from the supervisor's `current` environment.
///
/// Only [`CHILD_ENV_ALLOW`] passes, and of that nothing the default profile's `.env`
/// (`root_env_keys`) sets: the supervisor's own configuration loaded that file into its
/// environment, and it belongs to the default profile alone. A proxy URL holding credentials
/// (`user:password@`) is dropped; set it in the profile's own `.env`. The child gets `HERMES_HOME`
/// and [`SUPERVISOR_TOKEN_VAR`].
pub fn child_env(
    current: impl IntoIterator<Item = (OsString, OsString)>,
    root_env_keys: &BTreeSet<String>,
    home: &Path,
    token: &str,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = current
        .into_iter()
        .filter(|(key, value)| {
            let key = key.to_string_lossy();
            CHILD_ENV_ALLOW
                .iter()
                .any(|allowed| key.eq_ignore_ascii_case(allowed))
                && !root_env_keys
                    .iter()
                    .any(|root| key.eq_ignore_ascii_case(root))
                && !(key.to_ascii_uppercase().ends_with("_PROXY")
                    && proxy_has_credentials(&value.to_string_lossy()))
        })
        .collect();
    env.push(("HERMES_HOME".into(), home.as_os_str().to_owned()));
    env.push((SUPERVISOR_TOKEN_VAR.into(), token.into()));
    env
}

/// Whether a proxy URL names a user or password before its host.
fn proxy_has_credentials(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default().contains('@')
}

/// The keys `home`'s `.env` sets. An unreadable file sets none: the configuration loader could
/// not have read it either.
pub fn dotenv_keys(home: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(home.join(".env"))
        .unwrap_or_default()
        .lines()
        .filter_map(dotenv_assignment)
        .map(|(key, _)| key.to_string())
        .collect()
}

/// Resolve the profile and the administrator's directory before changing the child's
/// working directory. Startup also looks for project settings in that directory.
pub(super) fn profile_command(
    config: &super::supervisor::SupervisorConfig,
    home: &Path,
    token: &str,
) -> std::io::Result<tokio::process::Command> {
    let home = std::path::absolute(home)?;
    let mut env = child_env((config.env)(), &config.root_env_keys, &home, token);
    for (key, value) in &mut env {
        if key.eq_ignore_ascii_case("HERMES_MANAGED_DIR") && !value.is_empty() {
            *value = std::path::absolute(&*value)?.into_os_string();
        }
    }
    let mut command = child_command(&config.program, &config.args, env);
    // The re-executed test binary records coverage in the same run.
    #[cfg(all(test, coverage))]
    command.envs(Some("LLVM_PROFILE_FILE").zip(std::env::var_os("LLVM_PROFILE_FILE")));
    command.current_dir(home);
    Ok(command)
}

/// `program args`, run with exactly `env`, stdin and stdout piped to the supervisor and stderr
/// shared with it. Dropping the handle kills the child.
pub fn child_command(
    program: &Path,
    args: &[OsString],
    env: Vec<(OsString, OsString)>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    command
}

/// The line a supervised child prints once it serves, carrying its token.
pub fn ready_line(token: &str) -> String {
    serde_json::json!({ "ready": true, "token": token }).to_string()
}

/// Whether `line` is the readiness line for `token`. Any other output is not.
pub fn is_ready_line(line: &str, token: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .is_ok_and(|value| value["ready"] == true && value["token"].as_str() == Some(token))
}

/// The token when this process is a supervised child.
pub fn supervisor_token() -> Option<String> {
    std::env::var(SUPERVISOR_TOKEN_VAR)
        .ok()
        .filter(|token| !token.is_empty())
}

/// Resolves when `input` closes. A supervised child passes its stdin, which the supervisor holds
/// open for as long as it lives, so the child stops when its supervisor goes, whether it stopped
/// or died. The read runs on a thread of its own, which never holds up the process's exit.
pub async fn input_closed(mut input: impl std::io::Read + Send + 'static) {
    let (closed, wait) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut input, &mut std::io::sink());
        let _ = closed.send(());
    });
    let _ = wait.await;
}

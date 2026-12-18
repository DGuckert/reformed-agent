//! Reformed Agent Desktop (Tauri v2 shell) library modules and pre-window bootstrap.

pub mod cli;
pub mod gateway;
pub mod instance;
pub mod ipc;
pub mod markdown;
pub mod onboarding;
pub mod rpc;
pub mod sessions;
pub mod state;

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use cli::CliOutcome;
use instance::InstanceLock;
use state::AppState;

/// Outcome of pre-window CLI, endpoint validation, and single-instance lock checks.
#[derive(Debug)]
pub enum LaunchPlan {
    /// Print `--help` or `--version` output and exit with status 0 before GUI init.
    DisplayAndExit(String),
    /// All preflight checks succeeded; launch the Tauri window holding `lock`.
    Launch { state: AppState, lock: InstanceLock },
}

/// Startup failure before the Tauri runtime is initialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    message: String,
    exit_code: u8,
}

impl LaunchError {
    /// Exit status code to return from `main`.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        self.exit_code
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LaunchError {}

/// Runs all pre-GUI launch steps: CLI parsing, loopback URL validation, home directory
/// resolution, and zero-D-Bus single-instance lock acquisition.
pub fn prepare_launch(
    args: &[OsString],
    env_home: Option<OsString>,
    fallback_home: Option<PathBuf>,
) -> Result<LaunchPlan, LaunchError> {
    let cli = match cli::parse_from_args(args) {
        Ok(CliOutcome::DisplayAndExit(text)) => return Ok(LaunchPlan::DisplayAndExit(text)),
        Ok(CliOutcome::Run(cli)) => cli,
        Err(err) => {
            return Err(LaunchError {
                message: err.to_string(),
                exit_code: err.exit_code(),
            });
        }
    };

    let endpoint = match cli.gateway_url {
        Some(raw) => {
            let validated = gateway::validate_gateway_url(&raw).map_err(|err| LaunchError {
                message: format!("Invalid --gateway-url: {err}"),
                exit_code: 2,
            })?;
            Some(validated.normalized_url)
        }
        None => None,
    };

    let home = state::resolve_home_dir(env_home, fallback_home).map_err(|message| LaunchError {
        message,
        exit_code: 1,
    })?;
    let lock = instance::acquire(&home).map_err(|err| LaunchError {
        message: err.to_string(),
        exit_code: 1,
    })?;
    let app_state = AppState::with_home(
        cli.attach_gateway,
        cli.exit_after_first_frame,
        endpoint,
        Some(home),
    );

    Ok(LaunchPlan::Launch {
        state: app_state,
        lock,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::LaunchPlan;
    use super::prepare_launch;

    fn argv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn version_and_help_skip_lock_acquisition() {
        let plan = prepare_launch(&argv(&["reformed-desktop", "--version"]), None, None)
            .expect("--version should succeed without home dir");
        assert!(matches!(
            plan,
            LaunchPlan::DisplayAndExit(ref text)
                if text == &format!("reformed-desktop {}\n", env!("CARGO_PKG_VERSION"))
        ));
    }

    #[test]
    fn rejects_invalid_cli_and_non_loopback_gateway_url() {
        let bad_flag = prepare_launch(&argv(&["reformed-desktop", "--unknown"]), None, None)
            .expect_err("unknown flag must fail");
        assert_eq!(bad_flag.exit_code(), 2);
        assert!(!bad_flag.to_string().is_empty());

        let bad_url = prepare_launch(
            &argv(&["reformed-desktop", "--gateway-url", "https://example.com"]),
            None,
            None,
        )
        .expect_err("remote gateway url must fail");
        assert_eq!(bad_url.exit_code(), 2);
        assert!(bad_url.to_string().contains("loopback"));
    }

    #[test]
    fn prepares_launch_and_enforces_single_instance_lock() {
        let temp = TempDir::new().expect("tempdir should create");
        let home_env = Some(OsString::from(temp.path().as_os_str()));

        let plan = prepare_launch(
            &argv(&[
                "reformed-desktop",
                "--attach-gateway",
                "--gateway-url",
                "ws://127.0.0.1:9120/ws",
            ]),
            home_env.clone(),
            None,
        )
        .expect("first launch should succeed");

        assert!(matches!(
            plan,
            LaunchPlan::Launch { ref state, .. }
                if state.gateway_status().endpoint.as_deref() == Some("ws://127.0.0.1:9120/ws")
        ));

        let conflict = prepare_launch(&argv(&["reformed-desktop"]), home_env, None)
            .expect_err("second instance must fail lock");
        assert_eq!(conflict.exit_code(), 1);
        assert!(conflict.to_string().contains("already open"));
        drop(plan);
    }

    #[test]
    fn missing_home_directory_returns_exit_code_one() {
        let err = prepare_launch(&argv(&["reformed-desktop"]), None, None::<PathBuf>)
            .expect_err("missing home must fail");
        assert_eq!(err.exit_code(), 1);
        assert!(err.to_string().contains("HERMES_HOME"));
    }
}

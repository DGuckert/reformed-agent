//! Starting the profile's shared gateway with `reformed gateway ensure`, so a turn outlives the
//! window. The engine beside the app does the work, in the same scrubbed environment as the
//! private engine; the app adds no gateway code of its own.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use serde_json::Value;

use super::attach::{LocalSocketProvider, SharedProvider, SharedTarget};
use super::launch::command;
use super::Config;

/// Seconds `ensure` waits for a gateway it starts to answer.
const ENSURE_TIMEOUT_SECS: &str = "30";

/// Runs `<engine> gateway ensure` for the profile: `Ok` once a gateway answers, or why not.
pub fn ensure(config: &Config) -> Result<(), String> {
    let output = command(
        config,
        &[
            "gateway",
            "ensure",
            "--json",
            "--timeout",
            ENSURE_TIMEOUT_SECS,
        ],
    )
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .output()
    .map_err(|err| format!("the engine could not be started: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(refusal(&output.stdout))
}

/// The verdict's reason and detail, from the one JSON line `ensure` prints.
fn refusal(stdout: &[u8]) -> String {
    let verdict: Value = serde_json::from_slice(stdout).unwrap_or_default();
    let reason = verdict["reason_code"]
        .as_str()
        .or(verdict["state"].as_str())
        .unwrap_or("no verdict");
    match verdict["detail"].as_str() {
        Some(detail) => format!("{reason}: {detail}"),
        None => reason.to_owned(),
    }
}

/// Start-up for a shared gateway: returns `Ok` once one answers.
pub type Start = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Attaches to the profile's shared gateway and starts it first when none answers, so the
/// window's Restart button and a reconnect after `reformed gateway stop` bring it back.
pub struct EnsuringProvider {
    local: Arc<dyn SharedProvider>,
    start: Start,
}

impl EnsuringProvider {
    pub fn new(local: Arc<dyn SharedProvider>, start: Start) -> Self {
        Self { local, start }
    }

    /// The profile's control socket or pipe, started by the engine in `config`.
    pub fn for_profile(config: Config) -> Self {
        let local = Arc::new(LocalSocketProvider::new(config.home.clone()));
        Self::new(local, Arc::new(move || ensure(&config)))
    }
}

impl SharedProvider for EnsuringProvider {
    fn profile_home(&self) -> Option<&Path> {
        self.local.profile_home()
    }

    fn resolve(&self) -> Result<SharedTarget, String> {
        self.local.resolve().or_else(|err| {
            // A gateway that answers but cannot be trusted is not started again.
            if err.starts_with("permanent:") {
                return Err(err);
            }
            (self.start)().map_err(|why| format!("the shared gateway did not start ({why})"))?;
            self.local.resolve()
        })
    }
}

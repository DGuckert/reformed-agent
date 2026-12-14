//! Starting the profile's shared gateway with `reformed gateway ensure`, so a turn outlives the
//! window. The engine beside the app does the work, in the same scrubbed environment as the
//! private engine; the app adds no gateway code of its own. Only the window's start-up runs it:
//! a reconnect never starts a gateway again, so `gateway stop` stays stopped.

use std::process::Stdio;

use serde_json::Value;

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

/// The verdict's reason, from the one JSON line `ensure` prints. Its detail can quote the
/// gateway's log, so it is not shown.
fn refusal(stdout: &[u8]) -> String {
    let verdict: Value = serde_json::from_slice(stdout).unwrap_or_default();
    verdict["reason_code"]
        .as_str()
        .or(verdict["state"].as_str())
        .unwrap_or("no verdict")
        .to_owned()
}

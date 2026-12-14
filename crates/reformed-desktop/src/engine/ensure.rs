//! Starting the profile's shared gateway with `reformed gateway ensure`, so a turn outlives the
//! window. The engine beside the app does the work, in the same scrubbed environment as the
//! private engine; the app adds no gateway code of its own. Only the window's start-up runs it:
//! a reconnect never starts a gateway again, so `gateway stop` stays stopped.

use std::time::Duration;

use serde_json::Value;

use super::launch::run_bounded;
use super::Config;

/// Seconds `ensure` waits for a gateway it starts to answer.
const ENSURE_TIMEOUT_SECS: &str = "30";
/// How long the app waits for `ensure` itself before ending it: its own timeout, and some.
const ENSURE_DEADLINE: Duration = Duration::from_secs(45);
/// The most characters of a refusal's reason that are shown.
const MAX_REASON: usize = 40;

/// Runs `<engine> gateway ensure` for the profile: `Ok` once a gateway answers, or why not.
pub fn ensure(config: &Config) -> Result<(), String> {
    ensure_within(config, ENSURE_DEADLINE)
}

/// [`ensure`], ending the command and saying `no answer` if it has not ended within `deadline`.
pub fn ensure_within(config: &Config, deadline: Duration) -> Result<(), String> {
    let args = [
        "gateway",
        "ensure",
        "--json",
        "--timeout",
        ENSURE_TIMEOUT_SECS,
    ];
    let finished = run_bounded(config, &args, deadline)?;
    judge(finished.success, &finished.stdout)
}

/// Whether `ensure` found a gateway: it exited 0 and its one JSON line says `ready`. Otherwise
/// the verdict's reason, shown only in part, as it comes from another program.
fn judge(exited_zero: bool, stdout: &[u8]) -> Result<(), String> {
    let verdict: Value = serde_json::from_slice(stdout).unwrap_or_default();
    if exited_zero && verdict["state"] == "ready" {
        return Ok(());
    }
    Err(verdict["reason_code"]
        .as_str()
        .or(verdict["state"].as_str())
        .map_or_else(|| "no verdict".to_owned(), shown))
}

/// `reason` as it may be shown: ASCII letters, digits and '_' only, at most [`MAX_REASON`].
fn shown(reason: &str) -> String {
    reason
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(MAX_REASON)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{judge, shown};

    #[test]
    fn only_a_ready_verdict_with_exit_zero_counts() {
        let ready = br#"{"reason_code":null,"state":"ready"}"#;
        assert_eq!(judge(true, ready), Ok(()));
        assert_eq!(judge(false, ready), Err("ready".to_owned()));
        assert_eq!(
            judge(true, br#"{"reason_code":null,"state":"draining"}"#),
            Err("draining".to_owned())
        );
        assert_eq!(judge(true, b""), Err("no verdict".to_owned()));
        assert_eq!(
            judge(false, br#"{"reason_code":"deadline","state":"starting"}"#),
            Err("deadline".to_owned())
        );
    }

    #[test]
    fn a_reason_keeps_only_plain_characters_and_is_capped() {
        assert_eq!(shown("profile_mismatch"), "profile_mismatch");
        assert_eq!(shown("bad <b>code</b> \u{1b}[31m é!"), "badbcodeb31m");
        assert_eq!(shown(&"a".repeat(50)), "a".repeat(40));
    }
}

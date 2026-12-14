//! Starting the profile's shared gateway with `reformed gateway ensure`, so a turn outlives the
//! window. The engine beside the app does the work, in the same scrubbed environment as the
//! private engine; the app adds no gateway code of its own. Only the window's start-up runs it:
//! a reconnect never starts a gateway again, so `gateway stop` stays stopped.

use std::io::Read;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::launch::command;
use super::Config;

/// Seconds `ensure` waits for a gateway it starts to answer.
const ENSURE_TIMEOUT_SECS: &str = "30";
/// How long the app waits for `ensure` itself before ending it: its own timeout, and some.
const ENSURE_DEADLINE: Duration = Duration::from_secs(45);
/// The most of `ensure`'s output that is read; its verdict is one short line.
const VERDICT_BYTES: u64 = 65_536;
/// How long the output is waited for once `ensure` has ended. A process it left running may
/// still hold the pipe open.
const OUTPUT_GRACE: Duration = Duration::from_millis(500);
/// The most characters of a refusal's reason that are shown.
const MAX_REASON: usize = 40;

/// Runs `<engine> gateway ensure` for the profile: `Ok` once a gateway answers, or why not.
pub fn ensure(config: &Config) -> Result<(), String> {
    ensure_within(config, ENSURE_DEADLINE)
}

/// [`ensure`], ending the command and saying `no answer` if it has not ended within `deadline`.
pub fn ensure_within(config: &Config, deadline: Duration) -> Result<(), String> {
    let mut child = command(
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
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|err| format!("the engine could not be started: {err}"))?;
    let out = child.stdout.take().expect("standard output was piped");
    let (tx, output) = channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = out.take(VERDICT_BYTES).read_to_end(&mut text);
        let _ = tx.send(text);
    });
    let end = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("no answer".to_owned());
            }
        }
    };
    let stdout = output.recv_timeout(OUTPUT_GRACE).unwrap_or_default();
    judge(status.success(), &stdout)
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

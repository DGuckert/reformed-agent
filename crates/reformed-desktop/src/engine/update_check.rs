//! `reformed update --json`, run by the engine beside the app for the About page's update check.

use std::io::Read;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::launch::command;
use super::{span, Config};

/// The most of the engine's answer that is read; the answer is one short line.
const MAX_REPLY: u64 = 4096;

/// What the engine printed, or why it gave no answer: it could not be started, or it did not
/// finish within `deadline`, when it is killed.
pub fn run_update_check(config: &Config, deadline: Duration) -> Result<String, String> {
    let mut child = command(config, &["update", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("the engine could not be started: {err}"))?;
    let out = child.stdout.take().expect("standard output was piped");
    let (tx, answer) = channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = out.take(MAX_REPLY).read_to_end(&mut text);
        let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
    });
    let answered = answer.recv_timeout(deadline);
    let _ = child.kill();
    let _ = child.wait();
    answered.map_err(|_| format!("the engine did not answer within {}", span(deadline)))
}

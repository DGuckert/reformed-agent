//! Why a profile's child gateway did not report ready. The parent leaves a child's standard
//! error on the console and answers only 'it did not report ready', so a failed test starts each
//! child again as the parent does, with its standard error kept, and prints what it saw.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use hermes_desktop_gateway::ChildGateways;

/// For each named profile in `names` under `root`, in parallel: how its child started within
/// `wait` (its readiness line and how long that took, or why there was none), its exit status
/// once stopped, and what it wrote to standard error.
pub fn start_reports(
    children: &ChildGateways,
    root: &Path,
    names: &[&str],
    wait: Duration,
) -> String {
    std::thread::scope(|scope| {
        let reports: Vec<_> = names
            .iter()
            .map(|name| scope.spawn(move || start_report(children, root, name, wait)))
            .collect();
        reports
            .into_iter()
            .map(|report| report.join().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn start_report(children: &ChildGateways, root: &Path, name: &str, wait: Duration) -> String {
    let home = root.join("profiles").join(name);
    let token = hermes_desktop_gateway::new_token();
    let started = Instant::now();
    let spawned = children
        .command(&home, &token)
        .into_std()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return format!("child for {name}: cannot start: {e}"),
    };
    let stdout = child.stdout.take().expect("standard output is piped");
    let (ready, line) = std::sync::mpsc::channel();
    // Reads to the end, so the child never blocks on its output.
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.starts_with("HERMES_BACKEND_READY") {
                let _ = ready.send(line);
            }
        }
    });
    let outcome = match line.recv_timeout(wait) {
        Ok(line) => format!("printed {line:?} after {:.1?}", started.elapsed()),
        Err(RecvTimeoutError::Disconnected) => format!(
            "closed its output after {:.1?} without reporting ready",
            started.elapsed()
        ),
        Err(RecvTimeoutError::Timeout) => format!("did not report ready within {wait:?}"),
    };
    // A child still running is stopped here; one that had exited keeps its own status.
    let _ = child.kill();
    let status = child.wait();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    format!("child for {name}: {outcome}; exit {status:?}; standard error:\n{stderr}")
}

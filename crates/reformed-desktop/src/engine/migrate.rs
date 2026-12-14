//! `reformed migrate`, run once in the engine's scrubbed environment, for the import page.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use super::launch::command;
use super::Config;

/// What one run of `migrate` printed, and whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateOutcome {
    pub ok: bool,
    /// Standard output's lines, then standard error's, with trailing empty lines dropped.
    pub lines: Vec<String>,
}

/// Runs `migrate` with the given arguments, off the paint thread.
pub type Migrate = Arc<dyn Fn(Vec<String>) -> Result<MigrateOutcome, String> + Send + Sync>;

/// Runs `migrate <args>` and waits for it. The error is a program that could not be started.
pub fn run_migrate(config: &Config, args: &[String]) -> Result<MigrateOutcome, String> {
    let tail: Vec<&str> = std::iter::once("migrate")
        .chain(args.iter().map(String::as_str))
        .collect();
    let output = command(config, &tail)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("the engine could not be started: {err}"))?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&output.stderr).lines())
        .map(str::to_owned)
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Ok(MigrateOutcome {
        ok: output.status.success(),
        lines,
    })
}

/// `migrate` by the engine beside the running app, serving `home`.
pub fn migrate_for(home: PathBuf) -> Migrate {
    Arc::new(move |args: Vec<String>| run_migrate(&Config::discover(&home)?, &args))
}

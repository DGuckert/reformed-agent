//! Telling the user a newer release exists. The app asks only when the user presses 'Check for
//! updates' or has turned automatic checks on; the engine beside the app does the asking
//! (`reformed update --json`), and nothing is ever installed.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::engine::{self, Config};
use crate::proposal_review::sanitize_plain_text;

/// In the profile home: `yes` turns automatic checks on; anything else, or no file, leaves them off.
pub const PREFERENCE_FILE: &str = "desktop-update-check";
/// How often automatic checks run while the app is open, after the one at start-up.
pub const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the engine has to answer before it is killed.
pub const DEADLINE: Duration = Duration::from_secs(30);
/// The only pages 'Open release page' opens.
const RELEASE_PAGES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/");
const UNREADABLE: &str = "the engine's answer could not be read";

/// What one check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    UpToDate {
        current: String,
    },
    /// `page` is the release page, when it is one of GitHub's.
    Newer {
        version: String,
        page: Option<String>,
    },
    Failed(String),
}

impl Outcome {
    /// The About page's result line.
    pub fn message(&self) -> String {
        match self {
            Outcome::UpToDate { current } => format!("Reformed Agent {current} is up to date."),
            Outcome::Newer { version, .. } => format!("Version {version} is available."),
            Outcome::Failed(reason) => format!("The update check failed: {reason}"),
        }
    }
}

/// The update controls' state, read and changed by the screens.
#[derive(Debug, Default)]
pub struct UpdateState {
    /// Automatic checks are on.
    pub automatic: bool,
    /// A check is running.
    pub checking: bool,
    pub outcome: Option<Outcome>,
    /// Why the automatic-check setting could not be saved.
    pub save_error: Option<String>,
}

impl UpdateState {
    /// The home screen's line: only when automatic checks are on and found a newer version.
    pub fn notice(&self) -> Option<String> {
        match &self.outcome {
            Some(Outcome::Newer { version, .. }) if self.automatic => {
                Some(format!("Version {version} is available (About)."))
            }
            _ => None,
        }
    }
}

/// Runs one check; called off the paint thread.
pub type UpdateChecker = Arc<dyn Fn() -> Outcome + Send + Sync>;

/// The production checker: `reformed update --json` from the engine `config` names.
pub fn engine_checker(config: Result<Config, String>) -> UpdateChecker {
    Arc::new(move || match &config {
        Ok(config) => match engine::run_update_check(config, DEADLINE) {
            Ok(stdout) => parse_reply(&stdout),
            Err(reason) => Outcome::Failed(reason),
        },
        Err(reason) => Outcome::Failed(reason.clone()),
    })
}

/// Reads the last line `reformed update --json` printed.
pub fn parse_reply(stdout: &str) -> Outcome {
    let line = stdout.trim_end().lines().last().unwrap_or_default();
    let Ok(reply) = serde_json::from_str::<Value>(line) else {
        return Outcome::Failed(UNREADABLE.into());
    };
    let text = |key: &str| reply.get(key).and_then(Value::as_str);
    if let Some(error) = text("error") {
        return Outcome::Failed(sanitize_plain_text(error));
    }
    match (
        text("current"),
        text("latest"),
        reply.get("newer").and_then(Value::as_bool),
    ) {
        (Some(_), Some(version), Some(true)) => Outcome::Newer {
            version: sanitize_plain_text(version),
            page: text("url").and_then(release_page),
        },
        (Some(current), _, Some(false)) => Outcome::UpToDate {
            current: sanitize_plain_text(current),
        },
        _ => Outcome::Failed(UNREADABLE.into()),
    }
}

/// `url` in its normal form, when it is one of this project's release pages.
pub fn release_page(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    url.as_str().starts_with(RELEASE_PAGES).then(|| url.into())
}

/// Whether automatic checks are on in `home`.
pub fn automatic_checks(home: &Path) -> bool {
    std::fs::read_to_string(home.join(PREFERENCE_FILE)).is_ok_and(|text| text.trim() == "yes")
}

/// Turns automatic checks on or off in `home`.
pub fn save_automatic_checks(home: &Path, on: bool) -> Result<(), String> {
    std::fs::write(
        home.join(PREFERENCE_FILE),
        if on { "yes\n" } else { "no\n" },
    )
    .map_err(|err| format!("The setting could not be saved: {err}"))
}

/// How long until the next automatic check: `None` while they are off, zero when one is due.
/// `last` is when the last check of either kind started.
pub fn next_automatic_check(on: bool, last: Option<Instant>, now: Instant) -> Option<Duration> {
    on.then(|| {
        last.map_or(Duration::ZERO, |last| {
            INTERVAL.saturating_sub(now.saturating_duration_since(last))
        })
    })
}

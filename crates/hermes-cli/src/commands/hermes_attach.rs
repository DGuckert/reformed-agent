//! `--attach-hermes-home`: an upstream Hermes home used read-only.
//!
//! Its memories, skills and sessions are read alongside this home's own,
//! which win on a name or ID both hold; nothing in it is written and its
//! `.env` is not loaded. The readers are in
//! `hermes_tools::backends::attached_home` and `hermes_agent::context`.

use std::io::Read;
use std::path::Path;

/// Newest upstream `_config_version` this build knows: Hermes Agent v1.0.3's.
pub const KNOWN_CONFIG_VERSION: u64 = 58;
/// Largest attached `config.yaml` read for its version.
const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

/// Lines for stderr saying what the attached `home` provides and what it does not.
pub fn attach_notices(home: &Path) -> Vec<String> {
    if !home.is_dir() {
        return vec![format!(
            "Attached Hermes home {} is not a folder, so nothing is attached.",
            home.display()
        )];
    }
    let mut lines = vec![format!(
        "Attached Hermes home {} read-only: its memories, skills and sessions are used alongside this home's; nothing in it is written and its .env is not loaded.",
        home.display()
    )];
    if let Some(version) =
        config_version(&home.join("config.yaml")).filter(|version| *version > KNOWN_CONFIG_VERSION)
    {
        lines.push(format!(
            "Warning: its config.yaml is version {version}, newer than version {KNOWN_CONFIG_VERSION}, the newest this build knows; the home stays attached read-only."
        ));
    }
    let state_db = home.join("state.db");
    if let Err(reason) = hermes_tools::backends::attached_home::open_attached_state_db(&state_db) {
        lines.push(format!(
            "Its sessions are not searched: state.db: {reason}."
        ));
    }
    lines
}

/// `_config_version` from a regular `config.yaml`, read without following a link.
fn config_version(path: &Path) -> Option<u64> {
    let mut text = String::new();
    super::hermes_migrate::open_regular(path)
        .ok()?
        .take(MAX_CONFIG_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let config: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
    config.get("_config_version")?.as_u64()
}

#[cfg(test)]
#[path = "hermes_attach_tests.rs"]
mod tests;

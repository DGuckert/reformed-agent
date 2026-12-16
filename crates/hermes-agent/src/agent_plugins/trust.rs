//! The user's trust grants for package MCP servers,
//! `<HERMES_HOME>/plugin-trust.json`. A grant names the plugin folder, the
//! server and the commit the plugin was recorded at, so it holds only whilst
//! that commit is still the one recorded: an update drops it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Grant file name inside the Hermes home.
pub const TRUST_FILE: &str = "plugin-trust.json";
const VERSION: u32 = 1;

/// One server the user trusts at one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub plugin: String,
    pub server: String,
    pub commit: String,
    pub granted_at: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustFile {
    version: u32,
    grants: Vec<Grant>,
}

pub fn trust_path(hermes_home: &Path) -> PathBuf {
    hermes_home.join(TRUST_FILE)
}

/// The grants on file; none when there is no file. A file that is a link,
/// unreadable or of another version is an error.
pub fn load_grants(hermes_home: &Path) -> Result<Vec<Grant>, String> {
    let path = trust_path(hermes_home);
    if !crate::plugin_provenance::present(&path) {
        return Ok(Vec::new());
    }
    let text = crate::plugin_provenance::read_text(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file: TrustFile =
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    if file.version != VERSION {
        return Err(format!(
            "{}: unsupported version {}",
            path.display(),
            file.version
        ));
    }
    Ok(file.grants)
}

/// Whether `grants` trust `server` of `plugin` at the recorded `commit`.
pub fn is_granted(grants: &[Grant], plugin: &str, server: &str, commit: Option<&str>) -> bool {
    commit.is_some_and(|commit| {
        grants
            .iter()
            .any(|g| g.plugin == plugin && g.server == server && g.commit == commit)
    })
}

/// Serialise state edits without waiting across a prompt. Check the open
/// lock still names the same plain file before reading state.
pub fn lock_state(home: &Path) -> Result<std::fs::File, String> {
    let path = home.join("plugin-state.lock");
    let fail = |e: std::io::Error| {
        format!(
            "cannot write {}: cannot lock plugin state: {e}",
            trust_path(home).display()
        )
    };
    let file = match std::fs::File::create_new(&path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && crate::plugin_provenance::plain_file(&path) =>
        {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(fail)?
        }
        Err(e) => return Err(fail(e)),
    };
    file.try_lock().map_err(|e| fail(e.into()))?;
    let id = hermes_config::file_identity_from_file(&file);
    if !crate::plugin_provenance::plain_file(&path)
        || !id.is_some_and(|id| id.links == 1 && Some(id) == hermes_config::file_identity(&path))
    {
        return Err("plugin state lock changed or is linked".into());
    }
    Ok(file)
}

/// Trust `server` of `plugin` at `commit`, in place of any earlier grant for it.
pub fn grant(hermes_home: &Path, plugin: &str, server: &str, commit: &str) -> Result<(), String> {
    let _lock = lock_state(hermes_home)?;
    let mut grants = load_grants(hermes_home)?;
    grants.retain(|g| !(g.plugin == plugin && g.server == server));
    grants.push(Grant {
        plugin: plugin.into(),
        server: server.into(),
        commit: commit.into(),
        granted_at: jiff::Timestamp::now().to_string(),
    });
    save(hermes_home, grants)
}

/// Drop the grant for `server` of `plugin`; whether there was one.
pub fn revoke(hermes_home: &Path, plugin: &str, server: &str) -> Result<bool, String> {
    let _lock = lock_state(hermes_home)?;
    let mut grants = load_grants(hermes_home)?;
    let before = grants.len();
    grants.retain(|g| !(g.plugin == plugin && g.server == server));
    if grants.len() == before {
        return Ok(false);
    }
    save(hermes_home, grants)?;
    Ok(true)
}

fn save(hermes_home: &Path, grants: Vec<Grant>) -> Result<(), String> {
    let path = trust_path(hermes_home);
    let file = TrustFile {
        version: VERSION,
        grants,
    };
    let mut bytes = serde_json::to_vec_pretty(&file).expect("grants are plain strings");
    bytes.push(b'\n');
    hermes_config::atomic_write_bytes_no_follow(&path, &bytes, None)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
#[path = "trust_tests.rs"]
mod tests;

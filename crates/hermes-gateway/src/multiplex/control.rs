//! What `reformed --profile <name> gateway stop|start|restart|status` tells the supervising
//! gateway, through files in that profile's home, and the status file the supervisor keeps in
//! the default profile's home. Files keep it the same on every platform and need no listener.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::served::PARKED_MARKER;

/// A named profile's `<home>/gateway.restart`: the supervisor restarts that profile's child once
/// and removes the file.
pub const RESTART_MARKER: &str = "gateway.restart";

/// `<root>/gateway.children.json`: the supervisor's pid and each child's state. It exists only
/// whilst a supervisor runs; one left by a supervisor that died names a pid no longer serving.
pub const CHILDREN_FILE: &str = "gateway.children.json";

/// One supervised profile's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ChildState {
    Starting,
    Running {
        pid: u32,
    },
    Parked,
    /// Another gateway holds the profile's `gateway.lock`.
    Elsewhere {
        pid: Option<u32>,
    },
    /// The child exited; it starts again after this many seconds.
    Waiting {
        seconds: u64,
    },
    /// Never started, for the reason given.
    Held {
        reason: String,
    },
}

impl ChildState {
    pub fn describe(&self) -> String {
        match self {
            Self::Starting => "starting".into(),
            Self::Running { pid } => format!("running (PID {pid})"),
            Self::Parked => format!("parked ({PARKED_MARKER}; `gateway start` serves it again)"),
            Self::Elsewhere { pid: Some(pid) } => {
                format!("served elsewhere (its own gateway, PID {pid}); checked again each minute")
            }
            Self::Elsewhere { pid: None } => {
                "served elsewhere (its own gateway); checked again each minute".into()
            }
            Self::Waiting { seconds } => format!("exited; starting again in {seconds} s"),
            Self::Held { reason } => format!("not served: {reason}"),
        }
    }
}

/// The contents of [`CHILDREN_FILE`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildrenStatus {
    pub supervisor_pid: u32,
    pub children: BTreeMap<String, ChildState>,
}

impl ChildrenStatus {
    /// One line a profile, in name order.
    pub fn render(&self) -> String {
        let mut out = format!(
            "Profiles served by this gateway (PID {}):\n",
            self.supervisor_pid
        );
        if self.children.is_empty() {
            out.push_str("  none besides default\n");
        }
        for (name, state) in &self.children {
            out.push_str(&format!("  {name}: {}\n", state.describe()));
        }
        out
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `contents` to `path` via a sibling temp file, readable and writable by its
/// owner only on Unix.
fn write_owner_only(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let write_res = options.open(&tmp).and_then(|mut file| {
        file.write_all(contents)?;
        file.sync_all()
    });
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Removes `path`: whether it was there.
fn remove(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// `gateway stop` on a served profile: the supervisor stops its child and leaves it stopped.
pub fn park(home: &Path) -> std::io::Result<()> {
    write_owner_only(&home.join(PARKED_MARKER), b"")
}

/// `gateway start` on a parked profile: whether it was parked.
pub fn unpark(home: &Path) -> std::io::Result<bool> {
    remove(&home.join(PARKED_MARKER))
}

/// `gateway restart` on a served profile.
pub fn request_restart(home: &Path) -> std::io::Result<()> {
    write_owner_only(&home.join(RESTART_MARKER), b"")
}

/// Takes a pending restart request: whether there was one.
pub fn take_restart_request(home: &Path) -> bool {
    remove(&home.join(RESTART_MARKER)).unwrap_or(false)
}

pub fn write_status(root: &Path, status: &ChildrenStatus) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(status).map_err(std::io::Error::other)?;
    write_owner_only(&root.join(CHILDREN_FILE), &json)
}

/// The status file, if there is one that reads.
pub fn read_status(root: &Path) -> Option<ChildrenStatus> {
    let text = std::fs::read(root.join(CHILDREN_FILE)).ok()?;
    serde_json::from_slice(&text).ok()
}

pub fn remove_status(root: &Path) -> std::io::Result<bool> {
    remove(&root.join(CHILDREN_FILE))
}

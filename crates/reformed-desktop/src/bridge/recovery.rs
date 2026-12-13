//! Only the desktop that owns its child records an interrupted submission.
//! The gateway is authoritative for its transcript and admission status.
use std::path::{Path, PathBuf};

use hermes_config::loader::{
    atomic_write_bytes_no_follow, read_regular_file_no_follow, remove_file_no_follow, NoFollowRead,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::chat::{ChatState, Role, SubmitState};
use crate::client::Client;

#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Interrupted {
    session_id: String,
    input_id: String,
}

const READ_ERROR: &str = "Could not open the previous turn. A tool may already have run. Check desktop-interrupted.json in this profile before reconnecting.";
const RESUME_ERROR: &str = "Could not confirm the previous session. A tool may already have run. Reconnect to check again. To start fresh, move desktop-interrupted.json out of this profile.";

impl Interrupted {
    pub(super) fn capture(state: &SubmitState) -> Option<Self> {
        match state {
            SubmitState::Submitting {
                session_id, op_id, ..
            }
            | SubmitState::Streaming {
                session_id, op_id, ..
            }
            | SubmitState::Uncertain {
                session_id, op_id, ..
            } => Some(Self {
                session_id: session_id.clone(),
                input_id: op_id.clone(),
            }),
            _ => None,
        }
    }

    fn read(path: &Path) -> Result<Option<(Self, NoFollowRead)>, &'static str> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if meta.is_file() && meta.len() <= 512 => {}
            _ => return Err(READ_ERROR),
        }
        let file = read_regular_file_no_follow(path).map_err(|_| READ_ERROR)?;
        let saved: Self = serde_json::from_str(&file.content).map_err(|_| READ_ERROR)?;
        for id in [&saved.session_id, &saved.input_id] {
            if id.is_empty()
                || id.len() > 128
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(READ_ERROR);
            }
        }
        Ok(Some((saved, file)))
    }

    pub(super) fn save(&self, path: &Path) -> Result<(), &'static str> {
        let data = serde_json::to_vec(self).map_err(|_| READ_ERROR)?;
        atomic_write_bytes_no_follow(path, &data, None)
            .map_err(|_| "Could not save the interrupted session identifiers.")
    }
}

#[derive(Deserialize)]
struct Snapshot {
    session_id: String,
    replay_epoch: String,
    messages: Vec<Message>,
    pending: Vec<Admission>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct Admission {
    admission_id: String,
    input_id: Option<String>,
    status: String,
    text: String,
}

/// A response to the existing session.resume RPC. Keep the file handle until
/// the matching run, epoch and request own the reply.
pub(super) struct Recovery {
    path: PathBuf,
    saved: Interrupted,
    file: NoFollowRead,
    snapshot: Snapshot,
}

impl Recovery {
    pub(super) fn fetch(path: PathBuf, client: &Client) -> Result<Option<Self>, &'static str> {
        let Some((saved, file)) = Interrupted::read(&path)? else {
            return Ok(None);
        };
        let snapshot = client
            .request::<Snapshot>("session.resume", json!({"session_id": saved.session_id}))
            .wait()
            .map_err(|_| RESUME_ERROR)?;
        Ok(Some(Self {
            path,
            saved,
            file,
            snapshot,
        }))
    }

    pub(super) fn apply(self, chat: &mut ChatState, run: u64, epoch: &str, request: &str) {
        let Self {
            path,
            saved,
            file,
            snapshot,
        } = self;
        if !chat.owns_open(run, epoch, request) {
            return;
        }
        let mut matching = snapshot
            .pending
            .into_iter()
            .filter(|a| a.input_id.as_ref() == Some(&saved.input_id));
        let admission = matching.next();
        if snapshot.session_id != saved.session_id
            || snapshot.replay_epoch != epoch
            || matching.next().is_some()
        {
            chat.on_session_created(run, epoch, request, Err(RESUME_ERROR.into()));
            return;
        }
        // A concurrent close either leaves the old file in place or records
        // the restored pair. A failed removal must not admit the next turn.
        if remove_file_no_follow(&path, file).is_err() {
            chat.on_session_created(run, epoch, request, Err(READ_ERROR.into()));
            return;
        }
        chat.on_session_created(run, epoch, request, Ok(saved.session_id.clone()));
        for message in snapshot.messages {
            let role = match message.role.as_str() {
                "user" => Role::User,
                "assistant" => Role::Assistant,
                _ => continue,
            };
            chat.restore_message(role, message.content);
        }
        let warning = "Check the saved result before retrying. A tool may already have run.";
        let (prompt, admission_id, reason) = match admission {
            Some(a) if a.status == "unknown" => {
                let warning = "The window closed during this turn. A tool may already have run.";
                (a.text, Some(a.admission_id), warning)
            }
            Some(a) if matches!(a.status.as_str(), "queued" | "started") => {
                let warning =
                    "This turn is queued or running. Wait for the result before retrying.";
                (a.text, Some(a.admission_id), warning)
            }
            _ => (String::new(), None, warning),
        };
        chat.restore_interruption(saved.input_id, admission_id, prompt, reason);
    }
}

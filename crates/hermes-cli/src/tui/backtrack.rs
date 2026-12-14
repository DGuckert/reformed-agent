// ---------------------------------------------------------------------------
// Backtrack: Esc Esc picks an earlier prompt to edit and resend
// ---------------------------------------------------------------------------
//
// Port of upstream `hermes_cli/cli_backtrack.py`. On an idle, empty composer the
// first Esc primes (hint below) and the second opens a picker of the session's
// prompts, newest first; any other key cancels the prime, which has no time limit.
// Enter puts the picked prompt back in the composer and cuts nothing. Sending the
// edit archives the picked turn and everything after it in the saved session, as
// `/undo` does, and only then trims the conversation and sends the new text.
// Esc Esc while editing, an empty submit or a slash command cancels and removes
// nothing.

use super::*;
use hermes_agent::SessionPersistence;

pub(super) const BACKTRACK_PRIME_HINT: &str = "esc again to edit previous message";
pub(super) const BACKTRACK_NO_PREVIOUS: &str = "No previous message to edit.";
pub(super) const BACKTRACK_EDIT_CANCELLED: &str = "↺ Rewind cancelled; nothing was removed.";
pub(super) const BACKTRACK_STALE_PICK: &str =
    "↺ The conversation changed while the picker was open; nothing was picked or removed.";

/// A picked prompt, bound to the exact session history it was picked from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BacktrackEdit {
    session_id: String,
    /// Full-history fingerprint when the picker opened.
    fingerprint: u64,
    /// The prompt's position in that history.
    index: usize,
    /// The prompt's place among the user turns, oldest first.
    ordinal: usize,
    /// User turns in that history: the active turns the saved session must hold.
    user_turns: usize,
    content: Option<String>,
}

/// Deterministic FNV-1a fingerprint over the session id and every message in
/// the conversation so any insertion, deletion, or same-length replacement
/// invalidates an open picker or armed edit.
pub(super) fn history_fingerprint(app: &App) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    mix(&mut hash, app.session_id.as_bytes());
    mix(&mut hash, &(app.messages.len() as u64).to_le_bytes());
    for m in &app.messages {
        mix(&mut hash, format!("{:?}", m.role).as_bytes());
        mix(
            &mut hash,
            m.content.as_deref().unwrap_or_default().as_bytes(),
        );
        mix(
            &mut hash,
            m.tool_call_id.as_deref().unwrap_or_default().as_bytes(),
        );
        mix(&mut hash, m.name.as_deref().unwrap_or_default().as_bytes());
    }
    hash
}

/// Positions of every user turn, oldest first: the turns `/undo` counts.
fn user_turns(messages: &[Message]) -> Vec<usize> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == hermes_core::MessageRole::User)
        .map(|(index, _)| index)
        .collect()
}

impl BacktrackEdit {
    /// The prompt a picker entry names, if `app` still holds the exact history
    /// the picker showed. Entries carry `index:fingerprint_hex`.
    fn pick(app: &App, value: &str) -> Option<Self> {
        let (index, fp_hex) = value.split_once(':')?;
        let index: usize = index.parse().ok()?;
        let fingerprint = u64::from_str_radix(fp_hex, 16).ok()?;
        if history_fingerprint(app) != fingerprint {
            return None;
        }
        let turns = user_turns(&app.messages);
        let ordinal = turns.iter().position(|&turn| turn == index)?;
        Some(Self {
            session_id: app.session_id.clone(),
            fingerprint,
            index,
            ordinal,
            user_turns: turns.len(),
            content: app.messages[index].content.clone(),
        })
    }

    /// Whether `app` still holds the exact history this prompt was picked from.
    fn is_current(&self, app: &App) -> bool {
        history_fingerprint(app) == self.fingerprint
    }

    /// Archive the picked turn and every later row in the saved session, the
    /// rewind `/undo` runs, provided the saved session holds the same user turns
    /// and the same picked prompt.
    fn rewind_saved_session(&self, app: &App) -> Result<(), String> {
        match SessionPersistence::new(&app.state_root).rewind_active_user_turns_checked_with(
            &self.session_id,
            Some(self.user_turns),
            Some(self.content.as_deref()),
            self.user_turns - self.ordinal,
            |_, _, _| Ok(()),
        ) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                Err("the saved session is missing or does not match this conversation".into())
            }
            Err(err) => Err(err.to_string()),
        }
    }
}

impl TuiState {
    pub(super) fn backtrack_unprime(&mut self) {
        self.backtrack_primed = false;
        if self.status_message == BACKTRACK_PRIME_HINT {
            self.status_message.clear();
        }
    }

    /// Esc on an empty composer, or while an edit is armed. A running turn
    /// blocks the gesture.
    pub(super) fn backtrack_escape(&mut self, app: &App) {
        let primed = std::mem::take(&mut self.backtrack_primed);
        if self.processing {
            return;
        }
        let turns = user_turns(&app.messages);
        if !primed {
            self.backtrack_primed = true;
            if self.backtrack_edit.is_none() && !turns.is_empty() {
                self.status_message = BACKTRACK_PRIME_HINT.to_string();
            }
            return;
        }
        if self.backtrack_edit.take().is_some() {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return;
        }
        if turns.is_empty() {
            self.status_message = BACKTRACK_NO_PREVIOUS.to_string();
            return;
        }
        let fingerprint = history_fingerprint(app);
        let items = turns
            .iter()
            .enumerate()
            .rev()
            .map(|(ordinal, &index)| {
                let text = app.messages[index].content.as_deref().unwrap_or_default();
                PickerItem {
                    label: format!(
                        "{}. {}",
                        ordinal + 1,
                        truncate_chars(text.lines().next().unwrap_or_default(), 100)
                    ),
                    detail: String::new(),
                    value: format!("{index}:{fingerprint:016x}"),
                }
            })
            .collect();
        let title = "↺ Pick a prompt to edit (Enter edits, Esc closes)";
        self.open_modal(PickerModal::new(PickerKind::Backtrack, title, items));
        self.status_message.clear();
    }

    /// Put the picked prompt back in the composer; nothing is cut yet. A pick
    /// from a history that has since changed arms nothing.
    pub(super) fn backtrack_begin_edit(&mut self, app: &App, value: &str) {
        self.close_modal();
        let Some(edit) = BacktrackEdit::pick(app, value) else {
            self.status_message = BACKTRACK_STALE_PICK.to_string();
            return;
        };
        self.input = edit.content.clone().unwrap_or_default();
        self.cursor_position = self.input.len();
        self.status_message = format!(
            "↺ Editing prompt {} — Enter rewinds here and sends · Esc Esc cancels",
            edit.ordinal + 1
        );
        self.backtrack_edit = Some(edit);
    }

    /// Settle an armed edit as the composer is submitted: rewind to just before
    /// the picked prompt, or cancel. False keeps the composer, changes nothing
    /// and sends nothing.
    pub(super) fn backtrack_settle_submit(&mut self, app: &mut App) -> bool {
        let Some(edit) = self.backtrack_edit.take() else {
            return true;
        };
        let text = self.input.trim();
        if text.is_empty() || text.starts_with('/') {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return true;
        }
        let number = edit.ordinal + 1;
        if !edit.is_current(app) {
            self.status_message = format!(
                "The session changed since you picked prompt {number}; nothing was removed. \
                 Your edit is still in the composer; Enter sends it as a new message."
            );
            return false;
        }
        if let Err(err) = edit.rewind_saved_session(app) {
            self.status_message = format!(
                "Could not rewind to prompt {number}: {err}. Nothing was removed. \
                 Your edit is still in the composer; Enter sends it as a new message."
            );
            return false;
        }
        app.messages.truncate(edit.index);
        app.prune_ui_after_current_messages();
        self.push_activity(format!("↺ Rewound to prompt {number}; sending the edit."));
        true
    }
}

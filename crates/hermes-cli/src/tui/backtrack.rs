// ---------------------------------------------------------------------------
// Backtrack: Esc Esc picks an earlier prompt to edit and resend
// ---------------------------------------------------------------------------
//
// Port of upstream `hermes_cli/cli_backtrack.py`. On an idle, empty composer the
// first Esc primes (hint below) and the second opens a picker of the session's
// prompts, newest first; any other key cancels the prime, which has no time limit.
// Enter puts the picked prompt back in the composer and cuts nothing. Sending the
// edit runs the durable rewind `/undo` uses, then sends the new text. Esc Esc
// while editing, an empty submit or a slash command cancels and removes nothing.

const BACKTRACK_PRIME_HINT: &str = "esc again to edit previous message";
const BACKTRACK_NO_PREVIOUS: &str = "No previous message to edit.";
const BACKTRACK_EDIT_CANCELLED: &str = "↺ Rewind cancelled; nothing was removed.";

/// A picked prompt waiting for its edited text to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BacktrackEdit {
    ordinal: usize,
    expected: String,
    session_id: String,
}

/// Text of every user turn, oldest first: the turns `/undo` counts, so an
/// ordinal here is the turn it rewinds to.
fn backtrack_prompts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == hermes_core::MessageRole::User)
        .map(|m| m.content.clone().unwrap_or_default())
        .collect()
}

impl TuiState {
    fn backtrack_unprime(&mut self) {
        self.backtrack_primed = false;
        if self.status_message == BACKTRACK_PRIME_HINT {
            self.status_message.clear();
        }
    }

    /// Esc on an empty composer, or while an edit is armed. A running turn
    /// blocks the gesture.
    fn backtrack_escape(&mut self, app: &App) {
        let primed = std::mem::take(&mut self.backtrack_primed);
        if self.processing {
            return;
        }
        if !primed {
            self.backtrack_primed = true;
            if self.backtrack_edit.is_none() && !backtrack_prompts(&app.messages).is_empty() {
                self.status_message = BACKTRACK_PRIME_HINT.to_string();
            }
            return;
        }
        if self.backtrack_edit.take().is_some() {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return;
        }
        let prompts = backtrack_prompts(&app.messages);
        if prompts.is_empty() {
            self.status_message = BACKTRACK_NO_PREVIOUS.to_string();
            return;
        }
        let items = prompts
            .iter()
            .enumerate()
            .rev()
            .map(|(ordinal, text)| PickerItem {
                label: format!(
                    "{}. {}",
                    ordinal + 1,
                    truncate_chars(text.lines().next().unwrap_or_default(), 100)
                ),
                detail: String::new(),
                value: ordinal.to_string(),
            })
            .collect();
        let title = "↺ Pick a prompt to edit (Enter edits, Esc closes)";
        self.open_modal(PickerModal::new(PickerKind::Backtrack, title, items));
        self.status_message.clear();
    }

    /// Put the picked prompt back in the composer; nothing is cut yet.
    fn backtrack_begin_edit(&mut self, app: &App, ordinal: usize) {
        self.close_modal();
        let Some(text) = backtrack_prompts(&app.messages).into_iter().nth(ordinal) else {
            self.status_message = BACKTRACK_NO_PREVIOUS.to_string();
            return;
        };
        self.input = text.clone();
        self.cursor_position = self.input.len();
        self.backtrack_edit = Some(BacktrackEdit {
            ordinal,
            expected: text,
            session_id: app.session_id.clone(),
        });
        self.status_message = format!(
            "↺ Editing prompt {} — Enter rewinds here and sends · Esc Esc cancels",
            ordinal + 1
        );
    }

    /// Settle an armed edit as the composer is submitted: rewind to just before
    /// the picked prompt, or cancel. False keeps the composer and sends nothing.
    fn backtrack_settle_submit(&mut self, app: &mut App) -> bool {
        let Some(edit) = self.backtrack_edit.take() else {
            return true;
        };
        let text = self.input.trim();
        if text.is_empty() || text.starts_with('/') {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return true;
        }
        let number = edit.ordinal + 1;
        let prompts = backtrack_prompts(&app.messages);
        if edit.session_id != app.session_id || prompts.get(edit.ordinal) != Some(&edit.expected) {
            self.status_message = format!(
                "The session changed since you picked prompt {number}; nothing was removed. \
                 Your edit is still in the composer."
            );
            return false;
        }
        app.undo_last_n(prompts.len() - edit.ordinal);
        app.take_pending_input_prefill(); // the edit replaces the prompt /undo stages
        self.push_activity(format!("↺ Rewound to prompt {number}; sending the edit."));
        true
    }
}

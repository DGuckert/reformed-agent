//! Choose a reply to branch from, or retry or dismiss a branch the engine did not confirm.
use super::{egui, styled_button, AppState, Ui, UiAction};

pub(super) fn show_retries(ui: &mut Ui, state: &mut AppState, switch: bool) {
    let mut dismiss = None;
    for (id, (action, _)) in &state.chats.retries {
        let UiAction::BranchChat { number, .. } = action else {
            continue;
        };
        if state
            .chats
            .replies
            .as_ref()
            .is_some_and(|page| page.session_id != *id)
        {
            continue;
        }
        let name = state
            .chats
            .page
            .sessions
            .iter()
            .find(|entry| &entry.id == id)
            .map_or(id.as_str(), |entry| state.chats.label(entry));
        ui.push_id(("recover", id), |ui| {
            ui.label(format!(
                "Unconfirmed branch from {name}. Retrying checks for an existing copy first."
            ));
            ui.horizontal_wrapped(|ui| {
                let retry = ui.add_enabled(
                    switch,
                    styled_button(format!("Retry branch at reply {number}")),
                );
                let clear = ui.button("Dismiss retry");
                if state.chats.retries.len() > 1 {
                    ui.ctx().accesskit_node_builder(retry.id, |n| {
                        n.set_label(format!("Retry branch at reply {number} from {name}"))
                    });
                    ui.ctx().accesskit_node_builder(clear.id, |n| {
                        n.set_label(format!("Dismiss retry for {name}"))
                    });
                }
                if retry.clicked() {
                    state.actions.push(action.clone());
                }
                if clear.clicked() {
                    dismiss = Some(id.clone());
                }
            });
        });
    }
    if let Some(id) = dismiss {
        state.chats.retries.remove(&id);
    }
}

pub(super) fn show_replies(ui: &mut Ui, state: &mut AppState, switch: bool) {
    if ui
        .add_enabled(!state.chats.busy, egui::Button::new("All chats"))
        .clicked()
    {
        state.chats.replies = None;
        state.actions.push(UiAction::ListChats(0));
        return;
    }
    ui.label("A new chat includes the conversation up to the saved reply you choose. The original stays unchanged.");
    ui.label("A saved reply may be incomplete if the turn stopped or failed.");
    let Some(page) = &state.chats.replies else {
        return;
    };
    if page.points.is_empty() {
        ui.label("This chat has no saved replies available to branch from.");
    }
    egui::ScrollArea::vertical()
        .id_salt(("branch-points", &page.session_id))
        .show(ui, |ui| {
            for point in &page.points {
                ui.separator();
                ui.strong(&point.question);
                ui.label(&point.answer);
                if state.chats.retries.contains_key(&page.session_id) {
                    continue;
                }
                if ui
                    .add_enabled(
                        switch,
                        styled_button(format!("Branch at reply {}", point.number)),
                    )
                    .clicked()
                {
                    state.actions.push(UiAction::BranchChat {
                        id: page.session_id.clone(),
                        through: point.through_message_id,
                        digest: point.prefix_sha256.clone(),
                        number: point.number,
                    });
                }
            }
            if let Some(before) = &page.next_before {
                if ui
                    .add_enabled(!state.chats.busy, styled_button("Load earlier replies"))
                    .clicked()
                {
                    state.actions.push(UiAction::ListReplies {
                        id: page.session_id.clone(),
                        before: Some(before.clone()),
                    });
                }
            }
        });
}

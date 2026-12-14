//! Desktop navigation against older, busy and disconnected gateway responses.
use super::{
    chat, click, ready, type_field, until, window, window_and_client, DesktopApp, Duration,
    Harness, Queryable, SessionLifecycle, UiAction, Value,
};
use crate::{
    chat_helpers::{ready_with_epoch, rpc_error, rpc_reply, token, wait_until},
    fake::{Fake, Ws},
};
use futures::{SinkExt, StreamExt};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

fn wrong_receipts() -> [(&'static str, Value); 4] {
    [
        ("session_instance", json!("replaced")),
        ("session_id", json!("other")),
        ("action", json!("archive")),
        ("revision", json!(4)),
    ]
}

async fn serve(mut ws: Ws, legacy: bool) {
    ws.send(ready_with_epoch("live")).await.unwrap();
    let mut wrong = wrong_receipts().into_iter();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let row = |id: &str, age: u64| {
        let mut value =
            json!({"id":id,"title":id,"source":"cli","preview":"","updated_at":now-age});
        if !legacy {
            value["session_instance"] = json!("original");
        }
        value
    };
    while let Some(Ok(Message::Text(text))) = ws.next().await {
        let request: Value = serde_json::from_str(&text).unwrap();
        let id = &request["id"];
        let p = &request["params"];
        if request["method"] == "session.list" {
            assert!(p["catalogue"].get("search_messages").is_none());
        }
        let response = match request["method"].as_str().unwrap() {
            "session.create" => rpc_reply(id, json!({"session_id":"current"})),
            "session.list" if p["offset"] == 1 => {
                rpc_reply(id, json!({"sessions":[row("Blue",4_000)]}))
            }
            "session.list" if legacy => {
                rpc_reply(id, json!({"sessions":[row("Red",90)],"next_offset":1}))
            }
            "session.list" if p["catalogue"]["after_project"] == "A" => {
                rpc_reply(id, json!({"projects":["B"]}))
            }
            "session.list" if p["catalogue"]["query"] == "Red" => {
                assert_eq!(p["chat_view"], "active");
                let mut red = row("Red", 90);
                red["organisation"] = json!({"pinned":false,"archived":false,"revision":4});
                rpc_reply(
                    id,
                    json!({"sessions":[red],"projects":[],"chat_view":"active"}),
                )
            }
            "session.list" => rpc_reply(
                id,
                json!({"sessions":[row("Red",100_000),row("Blue",200_000),row("Draft",300_000)],
                "projects":["A"],"next_project":"A"}),
            ),
            "session.project.set" => match p["project"].as_str().unwrap() {
                "Moved" => rpc_error(id, 4091, "conflict"),
                "Lost" => rpc_error(id, 5000, "private error"),
                _ => rpc_reply(id, json!({"session_id":"other","project":p["project"]})),
            },
            "session.organize" if p["action"] == "archive" => rpc_error(id, 5000, "unconfirmed"),
            "session.organize" => {
                let mut receipt = p.clone();
                receipt["revision"] = json!(5);
                if let Some((key, value)) = wrong.next() {
                    receipt[key] = value;
                }
                rpc_reply(id, receipt)
            }
            "session.events.since" => rpc_reply(id, json!({"epoch":"live","latest_seq":0})),
            "session.resume" if legacy => rpc_error(id, -32003, "unavailable"),
            "session.resume" => {
                let session = &p["session_id"];
                let instance = if session == "Red" {
                    "replacement"
                } else {
                    "original"
                };
                rpc_reply(
                    id,
                    json!({
                        "session_id":session, "session_instance":instance,
                        "replay_epoch":"live", "last_sequence":0, "running":false,
                        "pending":[], "message_count":2, "messages":[
                            {"session_id":session,"role":"user","content":"Saved question"},
                            {"session_id":session,"role":"assistant","content":"Saved answer"}
                        ]
                    }),
                )
            }
            "session.branch_points" if p["session_id"] == "Draft" => {
                rpc_reply(id, json!({"session_id":"Draft","points":[]}))
            }
            "session.branch_points" if !legacy => {
                let mut page = json!({"session_id":p["session_id"],"points":[]});
                let digest = "a".repeat(64);
                let number = if p["before"].is_null() {
                    page["next_before"] = json!([4, digest]);
                    2
                } else {
                    assert_eq!(p["before"], json!([4, digest]));
                    1
                };
                page["points"] = json!([{"question":"Question","answer":"Answer","number":number,
                    "through_message_id":2*number,"prefix_sha256":digest}]);
                rpc_reply(id, page)
            }
            "session.branch" if p["through_message_id"] == 2 => rpc_error(id, 4090, "stale"),
            "session.branch" if p["session_id"] == "Red" => rpc_error(id, 4009, "busy"),
            "session.branch" => rpc_error(id, 5001, "unconfirmed"),
            _ => rpc_error(id, -32601, "method not found"),
        };
        if ws.send(response).await.is_err() {
            break;
        }
    }
}

fn visible(h: &mut Harness<'_, DesktopApp>, label: &str) {
    until(h, label, |h| h.query_by_label(label).is_some());
}

#[test]
fn without_an_engine_the_desktop_requests_a_connection_instead_of_reporting_an_empty_list() {
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(|cc| DesktopApp::build_from(&cc.egui_ctx, None, None, false));
    click(&mut h, "Chats");
    visible(&mut h, "Connect to the engine to see saved chats.");
    assert!(h
        .query_by_label("No saved chats here. Your first reply saves a conversation.")
        .is_none());
    assert!(h.query_by_label("Archived").is_none());
    click(&mut h, "Back");
}

#[test]
fn legacy_search_filters_loaded_rows_and_keeps_working_after_a_refused_action() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(serve(ws, true)));
    let mut h = window(fake.addr);
    let current = ready(&mut h, 0);
    click(&mut h, "Chats");
    visible(&mut h, "Open Red");
    assert!(h.query_by_label("Pinned").is_none());
    assert!(h.query_by_label("Archived").is_none());
    assert!(h.query_by_label("Find including messages").is_none());
    assert!(h.query_by_label("Pin Red").is_none());
    type_field(&mut h, "Search", "BLue");
    visible(&mut h, "No matches in the loaded chats.");
    click(&mut h, "Load more chats");
    visible(&mut h, "Open Blue");
    assert!(h.query_by_label("Open Red").is_none());
    click(&mut h, "Open Blue");
    visible(&mut h, "Could not load the chat. Refresh and try again.");
    click(&mut h, "Branch from Blue");
    visible(&mut h, "This engine does not support that chat action.");
    click(&mut h, "Clear");
    visible(&mut h, "Open Red");
    click(&mut h, "Back");
    assert_eq!(ready(&mut h, 0), current);
}

#[test]
fn earlier_replies_and_unconfirmed_branches_stay_with_the_right_chat() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(serve(ws, false)));
    let mut h = window(fake.addr);
    let current = ready(&mut h, 0);
    click(&mut h, "Chats");
    click(&mut h, "Branch from Draft");
    visible(
        &mut h,
        "This chat has no completed replies available to branch from.",
    );
    assert!(h.query_by_label("Branch at reply 1").is_none());
    click(&mut h, "All chats");
    click(&mut h, "Branch from Red");
    click(&mut h, "Load earlier replies");
    click(&mut h, "Branch at reply 1");
    visible(
        &mut h,
        "That saved chat changed. Refresh and choose it again.",
    );
    assert!(h.query_by_label("Retry branch at reply 1").is_none());
    click(&mut h, "Refresh");
    click(&mut h, "Branch at reply 2");
    visible(&mut h, "Wait for the current turn to finish.");
    h.state_mut()
        .state_mut()
        .actions
        .push(UiAction::BranchChat {
            id: "Red".into(),
            through: 2,
            digest: "a".repeat(64),
            number: 1,
        });
    visible(&mut h, "Retry or dismiss the earlier branch first.");
    click(&mut h, "All chats");
    click(&mut h, "Branch from Blue");
    click(&mut h, "Branch at reply 2");
    visible(
        &mut h,
        "Could not confirm the branch. Retry the same reply or check All chats.",
    );
    assert!(h.query_by_label("Dismiss retry for Red").is_none());
    click(&mut h, "All chats");
    visible(&mut h, "Retry branch at reply 2 from Blue");
    click(&mut h, "Dismiss retry for Red");
    visible(
        &mut h,
        "Unconfirmed branch from Blue. Retrying checks for an existing copy first.",
    );
    click(&mut h, "Dismiss retry");
    click(&mut h, "Back");
    assert_eq!(ready(&mut h, 0), current);
}

#[test]
fn a_late_open_never_discards_a_new_draft_or_switches_to_a_removed_row() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(serve(ws, false)));
    let mut h = window(fake.addr);
    let current = ready(&mut h, 0);
    click(&mut h, "Chats");
    visible(&mut h, "Open Blue");
    // A stale click and a double click are possible before the next paint.
    h.state_mut()
        .state_mut()
        .actions
        .push(UiAction::OpenChat("removed".into()));
    visible(&mut h, "That chat changed. Refresh the list.");
    h.state_mut()
        .state_mut()
        .actions
        .extend([UiAction::OpenChat("Blue".into()), UiAction::NewChat]);
    h.step();
    h.state_mut().state_mut().composer = "New draft".into();
    visible(&mut h, "The selected chat changed. Refresh and try again.");
    click(&mut h, "Back");
    assert_eq!(ready(&mut h, 0), current);
    assert_eq!(h.state_mut().state_mut().composer, "New draft");
}

#[test]
fn failed_stale_or_superseded_changes_cannot_replace_the_list_or_lose_the_draft() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(serve(ws, false)));
    let (mut h, client) = window_and_client(fake.addr);
    let current = ready(&mut h, 0);
    h.state_mut().state_mut().composer = "Keep me".into();
    click(&mut h, "Chats");
    visible(&mut h, "Open Red");
    assert!(h.query_by_label("Archived").is_none());
    type_field(&mut h, "Search", "Red");
    click(&mut h, "Find");
    click(&mut h, "Archive Red");
    visible(
        &mut h,
        "The change was not confirmed. Refresh to check the saved chat.",
    );
    for (key, _) in wrong_receipts() {
        click(&mut h, "Pin Red");
        visible(&mut h, "The saved chat changed. Refresh and try again.");
        assert!(h.query_by_label("Pin Red").is_some(), "{key}");
    }

    // Queue a valid receipt, then replace the gateway before the next paint.
    // The replacement reuses the session ID but has a different epoch.
    let next = Fake::start(Default::default(), |mut ws, log, _| {
        Box::pin(async move {
            ws.send(ready_with_epoch("next")).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                log.push(request["method"].as_str().unwrap());
                let result = json!({"session_id":"current"});
                if ws.send(rpc_reply(&request["id"], result)).await.is_err() {
                    break;
                }
            }
        })
    });
    let fence = || {
        let mut reply = client.request::<Value>("session.events.since", json!({}));
        wait_until("ordered gateway replies", || {
            matches!(reply.poll(), Some(Ok(_)))
        });
    };
    click(&mut h, "Pin Red");
    fence();
    client.connect(next.addr, token(), 1);
    next.log.wait_for("session.create");
    visible(&mut h, "The engine connection changed. Refresh the list.");
    fence();
    assert!(!next.log.lines().iter().any(|s| s == "session.list"));
    assert!(h.query_by_label("Open Red").is_none());
    click(&mut h, "Back");
    assert_eq!(current, ready(&mut h, 0));
    assert!(
        matches!(chat(&mut h).lifecycle, SessionLifecycle::Ready { epoch, .. } if epoch == "next")
    );
    assert_eq!(h.state_mut().state_mut().composer, "Keep me");
}

#[test]
fn an_unconfirmed_project_change_or_replaced_history_never_switches_the_chat() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(serve(ws, false)));
    let (mut h, client) = window_and_client(fake.addr);
    let current = ready(&mut h, 0);
    click(&mut h, "Chats");
    click(&mut h, "Load more projects");
    click(&mut h, "Filter by project");
    visible(&mut h, "Project · B");
    click(&mut h, "All projects");
    for (project, notice) in [
        (
            "Lost",
            "The project change was not confirmed. Retry or cancel and refresh.",
        ),
        ("Wrong", "The saved project changed. Refresh and try again."),
        (
            "Moved",
            "That project changed in another window. Refresh before trying again.",
        ),
    ] {
        click(&mut h, "Set project for Red");
        type_field(&mut h, "Project name", project);
        click(&mut h, "Save project");
        visible(&mut h, notice);
        if project != "Moved" {
            click(&mut h, "Cancel");
        }
    }
    click(&mut h, "Refresh");
    click(&mut h, "Open Red");
    visible(
        &mut h,
        "The engine could not verify this chat. Refresh the list.",
    );
    assert!(matches!(
        chat(&mut h).lifecycle, SessionLifecycle::Ready { session_id, .. } if session_id == current
    ));
    h.state_mut().state_mut().composer = "Keep this draft".into();
    h.state_mut().state_mut().actions.push(UiAction::NewChat);
    visible(
        &mut h,
        "Finish the current turn and clear your draft first.",
    );
    client.close();
    visible(&mut h, "The engine connection changed. Refresh the list.");
    assert!(h.query_by_label("Open Red").is_none());
    click(&mut h, "Refresh");
    visible(&mut h, "Wait for the engine to connect, then refresh.");
    click(&mut h, "Back");
    assert_eq!(h.state_mut().state_mut().composer, "Keep this draft");
}

/// Opens a chat but never answers a request for the saved chats.
async fn silent(mut ws: Ws) {
    ws.send(ready_with_epoch("live")).await.unwrap();
    while let Some(Ok(Message::Text(text))) = ws.next().await {
        let request: Value = serde_json::from_str(&text).unwrap();
        let id = &request["id"];
        let response = match request["method"].as_str().unwrap() {
            "session.create" => rpc_reply(id, json!({"session_id":"current"})),
            "session.list" => continue,
            _ => rpc_error(id, -32601, "method not found"),
        };
        ws.send(response).await.unwrap();
    }
}

#[test]
fn a_list_the_engine_never_answers_is_abandoned_at_the_deadline() {
    let fake = Fake::start(Default::default(), |ws, _, _| Box::pin(silent(ws)));
    let mut h = window(fake.addr);
    ready(&mut h, 0);
    let app = h.state_mut();
    let window = std::mem::replace(app, DesktopApp::new(Default::default(), false));
    *app = window.with_verify_timeout(Duration::from_millis(50));
    click(&mut h, "Chats");
    visible(&mut h, "Could not load the chat. Refresh and try again.");
    click(&mut h, "Refresh");
}

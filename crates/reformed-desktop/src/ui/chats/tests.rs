use super::*;
use egui_kittest::{
    kittest::{NodeT, Queryable},
    Harness,
};
use serde_json::{json, Value};

fn row(id: &str, name: &str) -> Value {
    json!({"id":id,"title":name,"source":"desktop","updated_at":0,"preview":"", "session_instance":"a".repeat(32)})
}

fn page(value: Value) -> Page {
    serde_json::from_value(value).unwrap()
}

#[test]
fn real_names_take_precedence_over_generated_numbers_across_pages() {
    let mut chats = Chats::default();
    chats
        .load(
            0,
            page(json!({"sessions":[row("b","Plan"), row("a","Plan")], "next_offset":2})),
        )
        .unwrap();
    chats
        .load(
            2,
            page(json!({"sessions":[row("a","Plan"),row("c","Plan (1)")]})),
        )
        .unwrap();
    let labels: Vec<_> = chats
        .page
        .sessions
        .iter()
        .map(|entry| chats.label(entry))
        .collect();
    assert_eq!(labels, ["Plan (3)", "Plan (2)", "Plan (1)"]);
    assert!(chats.page.projects.is_none());
    assert_eq!(chats.page.next_offset, None);
    assert!(chats.load(2, page(json!({"sessions":[]}))).is_err());
}

#[test]
fn stale_or_crossed_pages_do_not_replace_the_visible_entries() {
    let mut chats = Chats::default();
    let first = json!({"sessions":[row("c","Plan")],"next_offset":1,
        "next_cursor":["2026","c"],"projects":["A","B"],"next_project":"B"});
    chats.load(0, page(first.clone())).unwrap();
    for (offset, mut value) in [(2, first.clone()), (1, first.clone()), (0, first)] {
        value["next_offset"] = json!(offset + 1);
        if offset == 0 {
            value["projects"] = json!(["B", "A"]);
        }
        if offset == 1 {
            value["next_cursor"] = json!(["2027", "c"]);
        }
        assert!(chats.load(offset, page(value)).is_err());
        assert_eq!(chats.page.sessions.len(), 1);
        assert_eq!(chats.page.next_offset, Some(1));
    }
    for invalid in [
        json!({"sessions":[row("b","Plan")],"next_offset":2}),
        json!({"sessions":[row("b","Plan")],"next_offset":2,"next_cursor":["2025","not-b"]}),
        json!({"sessions":[row("","Plan")]}),
    ] {
        assert!(chats.load(1, page(invalid)).is_err());
    }
    let names = |projects: Value| serde_json::from_value(json!({"projects":projects})).unwrap();
    assert!(chats.load_projects("A", names(json!(["C"]))).is_err());
    assert!(chats.load_projects("B", names(json!(["B"]))).is_err());
    chats.load_projects("B", names(json!(["C"]))).unwrap();
    chats
        .load(1, page(json!({"sessions":[row("b","Plan")]})))
        .unwrap();
    assert_eq!(chats.page.projects.unwrap(), ["A", "B", "C"]);
    assert_eq!(chats.page.sessions.len(), 2);
}

#[test]
fn only_acknowledged_views_accept_their_own_rows_and_pages() {
    let mut chats = Chats {
        view: View::Archived,
        ..Default::default()
    };
    let mut one = row("one", "Plan");
    one["organisation"] = json!({"pinned":true,"archived":true,"revision":2});
    let mut archive = json!({"chat_view":"archived", "projects":[], "sessions":[one],
        "next_cursor":["2026","one"],"next_offset":1});
    chats.load(0, page(archive.clone())).unwrap();
    // An older gateway cannot confirm the next page belongs in this view.
    assert!(chats
        .load(1, page(json!({"sessions":[row("old","Other")]})))
        .is_err());
    archive["chat_view"] = json!("active");
    assert!(chats.load(0, page(archive.clone())).is_err());
    archive["chat_view"] = json!("archived");
    archive["sessions"][0]["organisation"]["archived"] = json!(false);
    assert!(chats.load(0, page(archive.clone())).is_err());
    archive["sessions"][0]["organisation"] = Value::Null;
    assert!(chats.load(0, page(archive)).is_err());
    assert_eq!(chats.page.sessions[0].id, "one");
    assert_eq!(chats.page.chat_view, Some(View::Archived));
    // A full reload against an older gateway drops the controls and their filter.
    chats
        .load(
            0,
            page(json!({"projects":[], "sessions":[row("old","Other")]})),
        )
        .unwrap();
    assert_eq!(chats.page.chat_view, None);
    assert_eq!(chats.view, View::Active);
}

#[test]
fn a_message_search_rejects_the_wrong_mode_and_resumes_past_non_matching_chats() {
    let mut chats = Chats {
        query: "phrase".into(),
        search_messages: true,
        ..Default::default()
    };
    let mut first = json!({"projects":[], "chat_view":"active", "sessions":[],
        "next_offset":30, "next_cursor":["2026","b"]});
    assert!(chats.load(0, page(first.clone())).is_err());
    first["search_messages"] = json!(false);
    assert!(chats.load(0, page(first.clone())).is_err());
    first["search_messages"] = json!(true);
    first["search_incomplete"] = json!(true);
    chats.load(0, page(first.clone())).unwrap();
    assert!(chats.page.sessions.is_empty());
    assert!(chats.load(30, page(first.clone())).is_err());
    let mut hit = row("a", "Plan");
    hit["organisation"] = json!({"pinned":false,"archived":false,"revision":0});
    hit["message_match"] = json!(true);
    let mut last = json!({"sessions":[hit],"chat_view":"active","search_messages":true});
    chats.load(30, page(last.clone())).unwrap();
    assert!(chats.page.search_incomplete);
    assert_eq!(chats.page.sessions[0].id, "a");
    chats.search_messages = false;
    last["search_messages"] = json!(false);
    last["projects"] = json!([]);
    assert!(chats.load(0, page(last)).is_err());
    chats
        .load(0, page(json!({"projects":[],"sessions":[]})))
        .unwrap();
    assert!(!chats.page.search_incomplete);
}

#[test]
fn empty_message_results_offer_the_next_group_and_explain_skipped_messages() {
    let mut state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    state.chats.query = "ferry".into();
    state.chats.search_messages = true;
    let first = page(
        json!({"chat_view":"active", "projects":[], "search_messages":true,
        "sessions":[], "next_offset":30, "next_cursor":["2026","b"]}),
    );
    state.chats.load(0, first).unwrap();
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run();
    let more = "No matches in this group. Search older chats to continue.";
    let partial = "Some messages could not be searched.";
    h.get_by_label(more);
    assert!(h.query_by_label(partial).is_none());
    h.get_by_label("Search older chats").click();
    h.step();
    assert_eq!(h.state_mut().take_actions(), [UiAction::ListChats(30)]);

    let last = page(
        json!({"chat_view":"active", "sessions":[], "search_messages":true,
        "search_incomplete":true}),
    );
    h.state_mut().chats.load(30, last).unwrap();
    h.run();
    h.get_by_label(partial);
    assert!(h.query_by_label(more).is_none());
    assert!(h.query_by_label("Search older chats").is_none());
    assert!(h
        .query_by_label("No chats match. Clear the search or choose another project.")
        .is_none());
}

#[test]
fn older_replies_require_the_same_chat_and_a_decreasing_cursor() {
    let mut chats = Chats::default();
    let cursor = |id| (id, "f".repeat(64));
    let reply = |id: &str, through: i64, next: Option<i64>| {
        serde_json::from_value(json!({"session_id":id, "points":[{"number":1,
            "through_message_id":through,"prefix_sha256":"f".repeat(64),"question":"Q","answer":"A"}],
            "next_before":next.map(cursor)})).unwrap()
    };
    chats
        .load_replies("chat", None, reply("chat", 20, Some(20)))
        .unwrap();
    for invalid in [
        serde_json::from_value(json!({"session_id":"chat", "points":[]})).unwrap(),
        reply("other", 10, None),
        reply("chat", 21, None),
        reply("chat", 10, Some(9)),
        reply("chat", 0, None),
    ] {
        assert!(chats
            .load_replies("chat", Some(cursor(20)), invalid)
            .is_err());
    }
    assert!(chats
        .load_replies("chat", Some(cursor(19)), reply("chat", 10, None))
        .is_err());
    chats
        .load_replies("chat", Some(cursor(20)), reply("chat", 10, None))
        .unwrap();
    let page = chats.replies.unwrap();
    assert_eq!(page.points.len(), 2);
    assert_eq!(page.next_before, None);
}

#[test]
fn an_organised_chat_is_shown_only_in_a_chosen_view() {
    let mut value = row("a", "Plan");
    value["organisation"] = json!({"revision":0, "pinned":false, "archived":false});
    let entry: Entry = serde_json::from_value(value).unwrap();
    assert!(entry.in_view(Some(View::Active)));
    assert!(!entry.in_view(None));
}

#[test]
fn an_empty_list_from_an_older_engine_explains_how_chats_are_saved() {
    let state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run();
    h.get_by_label("No saved chats here. Your first reply saves a conversation.");
}

#[test]
fn only_unconfirmed_branches_offer_a_retry() {
    let mut state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    let branch = UiAction::BranchChat {
        id: "b".into(),
        through: 2,
        digest: "f".repeat(64),
        number: 1,
    };
    let retries = &mut state.chats.retries;
    retries.insert("a".into(), (UiAction::NewChat, "key".into()));
    retries.insert("b".into(), (branch, "key".into()));
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run();
    h.get_by_label("Dismiss retry for b");
    assert!(h.query_by_label("Dismiss retry for a").is_none());
}

#[test]
fn without_loaded_replies_only_the_way_back_is_offered() {
    let mut h = Harness::builder().allow_missing_glyphs().build_ui_state(
        |ui, state| replies::show_replies(ui, state, true),
        AppState::default(),
    );
    h.run();
    h.get_by_label("All chats");
    h.get_by_label("A saved reply may be incomplete if the turn stopped or failed.");
    let none = "This chat has no saved replies available to branch from.";
    assert!(h.query_by_label(none).is_none());
}

#[test]
fn the_project_editor_shows_nothing_without_a_chat_to_edit() {
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(projects::edit, AppState::default());
    h.run();
    assert!(h.query_by_label("Set project").is_none());
}

#[test]
fn age_validate_and_load_cover_boundary_conditions() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(age(now), "just now");
    assert_eq!(age(now - 120), "2 min ago");
    assert_eq!(age(now - 7200), "2 h ago");
    assert_eq!(age(now - 90_000), "1 day ago");
    assert_eq!(age(now - 200_000), "2 days ago");

    assert!(projects::validate(&["a".repeat(64)], None, "").is_ok());
    assert!(projects::validate(&["a".repeat(65)], None, "").is_err());
    assert!(projects::validate(&["a".into()], Some("b"), "").is_err());

    let mut chats = Chats::default();
    // Non-catalogue page must reject chat_view even when it matches self.view.
    assert!(chats
        .load(
            0,
            page(json!({"sessions":[row("a","Plan")],"chat_view":"active"}))
        )
        .is_err());
    // A fresh offset=0 load may have a cursor >= the previous page's cursor.
    chats
        .load(
            0,
            page(json!({"sessions":[row("a","Plan")],"next_offset":1,"next_cursor":["2025","a"],"projects":[]})),
        )
        .unwrap();
    chats
        .load(
            0,
            page(json!({"sessions":[row("b","Plan")],"next_offset":1,"next_cursor":["2026","b"],"projects":[]})),
        )
        .unwrap();
    assert_eq!(chats.page.sessions[0].id, "b");
}

#[test]
fn preview_and_busy_search_and_unchanged_project_guards_hold() {
    // Preview label is rendered only when both title and preview are non-empty.
    let mut state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    state
        .chats
        .load(
            0,
            page(json!({
                "sessions": [
                    {"id":"no-title","title":"","source":"desktop","updated_at":0,"preview":"fallback-preview","session_instance":"a".repeat(32)},
                    {"id":"with-title","title":"Has title","source":"desktop","updated_at":0,"preview":"separate-preview","session_instance":"a".repeat(32)},
                    {"id":"no-preview","title":"Only title","source":"desktop","updated_at":0,"preview":"","session_instance":"a".repeat(32)}
                ],
                "projects": []
            })),
        )
        .unwrap();
    state.chats.page.search_messages = Some(false);
    state.chats.busy = true;
    state.chats.filter = "needle".into();
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run_steps(2);
    // fallback-preview appears only once (as the strong name, not duplicated as a preview label).
    assert_eq!(h.query_all_by_label("fallback-preview").count(), 1);
    assert_eq!(h.query_all_by_label("separate-preview").count(), 1);
    // While busy with non-empty filter, "Find including messages" stays disabled.
    let find_msgs = h.get_by_label("Find including messages");
    assert!(find_msgs.accesskit_node().is_disabled());

    // Pressing Enter in the project editor when the name is unchanged emits no SetProject action.
    let entry: Entry = serde_json::from_value(json!({
        "id": "c1",
        "title": "Chat",
        "source": "desktop",
        "updated_at": 0,
        "preview": "",
        "project": "Work",
        "session_instance": "a".repeat(32)
    }))
    .unwrap();
    let mut edit_state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    edit_state.chats.editing = Some(projects::Editor::new(&entry, "Chat"));
    let mut eh = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(projects::edit, edit_state);
    eh.run();
    assert!(eh
        .get_by_label("Save project")
        .accesskit_node()
        .is_disabled());
    assert!(eh.state().actions.is_empty());
    assert!(projects::enter_saves(true, true, true));
    assert!(!projects::enter_saves(false, true, true));
    assert!(!projects::enter_saves(true, false, true));
    assert!(!projects::enter_saves(true, true, false));
}

#[test]
fn in_view_load_guards_and_show_banner_and_clear_button_kill_residual_mutants() {
    // 1. Entry::in_view(Some(View::Pinned)) requires !archived && pinned
    let archived_pinned: Entry = serde_json::from_value(json!({
        "id": "p1", "title": "T", "source": "desktop", "updated_at": 0, "preview": "",
        "organisation": {"pinned": true, "archived": true, "revision": 1}
    }))
    .unwrap();
    let active_unpinned: Entry = serde_json::from_value(json!({
        "id": "p2", "title": "T", "source": "desktop", "updated_at": 0, "preview": "",
        "organisation": {"pinned": false, "archived": false, "revision": 1}
    }))
    .unwrap();
    let active_pinned: Entry = serde_json::from_value(json!({
        "id": "p3", "title": "T", "source": "desktop", "updated_at": 0, "preview": "",
        "organisation": {"pinned": true, "archived": false, "revision": 1}
    }))
    .unwrap();
    assert!(archived_pinned.organisation.is_some());
    assert!(active_unpinned.organisation.is_some());
    assert!(active_pinned.organisation.is_some());
    assert!(!archived_pinned.in_view(Some(View::Pinned)));
    assert!(!active_unpinned.in_view(Some(View::Pinned)));
    assert!(active_pinned.in_view(Some(View::Pinned)));

    // 2. Chats::load_replies rejects duplicate through_message_id (< vs <=)
    let mut chats = Chats::default();
    let digest = "a".repeat(64);
    let dup_replies: Replies = serde_json::from_value(json!({
        "session_id": "s1",
        "points": [
            {"through_message_id": 5, "prefix_sha256": digest, "number": 2, "question": "q2", "answer": "a2"},
            {"through_message_id": 5, "prefix_sha256": digest, "number": 1, "question": "q1", "answer": "a1"}
        ]
    }))
    .unwrap();
    assert!(chats.load_replies("s1", None, dup_replies).is_err());

    // 3. Chats::load rejects search_incomplete when !search_messages
    assert!(chats
        .load(
            0,
            page(json!({"sessions": [], "projects": [], "search_incomplete": true}))
        )
        .is_err());

    // 4. Chats::load rejects chat_view when !catalogue, and mismatched chat_view when catalogue
    assert!(chats
        .load(0, page(json!({"sessions": [], "chat_view": "active"})))
        .is_err());
    assert!(chats
        .load(
            0,
            page(json!({"sessions": [], "projects": [], "chat_view": "archived"}))
        )
        .is_err());

    // 5. show() banners: ready+empty -> no banner, no Clear button when filter&query empty
    let ready_chat = crate::chat::ChatSnapshot {
        lifecycle: crate::chat::SessionLifecycle::Ready {
            run: 1,
            epoch: "e".into(),
            session_id: "s".into(),
        },
        submit: crate::chat::SubmitState::Idle,
        stopping: false,
        transcript: Vec::new(),
        last_seq: 0,
        last_error: None,
        confirmed_seq: 0,
        confirmed_prompt: None,
        defaults: Default::default(),
    };
    let mut s_ready = AppState {
        screen: Screen::Chats,
        chat: Some(ready_chat.clone()),
        ..Default::default()
    };
    s_ready.chats.page.projects = Some(vec![]);
    let mut h_ready = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, s_ready);
    h_ready.run();
    assert!(h_ready
        .query_by_label("Send or clear your draft before switching chats.")
        .is_none());
    assert!(h_ready
        .query_by_label("Wait for the current turn to finish and the engine to connect.")
        .is_none());
    assert!(h_ready.query_by_label("Clear").is_none());

    // 6. show() banner when defaults.updating == true (can_submit && !updating)
    let mut updating_chat = ready_chat.clone();
    updating_chat.defaults.updating = true;
    let s_upd = AppState {
        screen: Screen::Chats,
        chat: Some(updating_chat),
        ..Default::default()
    };
    let mut h_upd = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, s_upd);
    h_upd.run();
    assert!(h_upd
        .query_by_label("Wait for the current turn to finish and the engine to connect.")
        .is_some());

    // 7. show() banner when composer is non-empty
    let s_draft = AppState {
        screen: Screen::Chats,
        chat: Some(ready_chat),
        composer: "draft".into(),
        ..Default::default()
    };
    let mut h_draft = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, s_draft);
    h_draft.run();
    assert!(h_draft
        .query_by_label("Send or clear your draft before switching chats.")
        .is_some());
}

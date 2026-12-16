//! Drive the same DesktopApp as the window, with the real local gateway and a
//! scripted provider. Opening history must never call the provider.
use super::{secret, start_gateway, Arc, Client, Duration, Instant, Mutex, Token};
use egui_kittest::{
    kittest::{NodeT, Queryable},
    Harness,
};
use reformed_desktop::{
    app::DesktopApp,
    bridge::{Bridge, MAX_NOTIFICATIONS},
    chat::{ChatSnapshot, SessionLifecycle},
    ui::{Screen, UiAction},
};
use serde_json::Value;

#[path = "saved_chat_guards.rs"]
mod guards;
#[path = "saved_chat_organisation.rs"]
mod organisation;

fn window(addr: std::net::SocketAddr) -> Harness<'static, DesktopApp> {
    window_and_client(addr).0
}

fn window_and_client(addr: std::net::SocketAddr) -> (Harness<'static, DesktopApp>, Client) {
    let (client, events) = Client::new(|| {});
    let bridge = Bridge::from_client(
        client.clone(),
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(addr, Token::new(secret()).unwrap(), 1);
    let mut slot = Some(bridge);
    let window = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::build_from(&cc.egui_ctx, None, None, false)
                .with_bridge(slot.take().unwrap())
        });
    (window, client)
}

#[track_caller]
fn until(
    h: &mut Harness<'_, DesktopApp>,
    what: &str,
    mut done: impl FnMut(&mut Harness<'_, DesktopApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        h.step();
        if done(h) {
            return;
        }
        if Instant::now() >= deadline {
            let snapshot = chat(h);
            let state = h.state_mut().state_mut();
            panic!("timed out waiting for {what}, screen {:?}, engine {:?}, lifecycle {:?}, {} messages, submit {:?}, last error {:?}",
                state.screen, state.engine_status, snapshot.lifecycle, snapshot.transcript.len(),
                std::mem::discriminant(&snapshot.submit), snapshot.last_error);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn chat(h: &mut Harness<'_, DesktopApp>) -> ChatSnapshot {
    h.state_mut().state_mut().chat.clone().unwrap()
}

#[track_caller]
fn ready(h: &mut Harness<'_, DesktopApp>, n: usize) -> String {
    until(h, &format!("settled chat with {n} messages"), |h| {
        let snapshot = chat(h);
        h.state_mut().state_mut().screen == Screen::Home
            && snapshot.can_submit()
            && snapshot.transcript.len() == n
            && snapshot
                .transcript
                .iter()
                .all(|m| m.status == reformed_desktop::chat::MessageStatus::Complete)
    });
    let SessionLifecycle::Ready { session_id, .. } = chat(h).lifecycle else {
        unreachable!()
    };
    session_id
}

fn click(h: &mut Harness<'_, DesktopApp>, label: &str) {
    until(h, label, |h| {
        h.query_by_label(label)
            .is_some_and(|node| !node.accesskit_node().is_disabled())
    });
    h.get_by_label(label).click();
    h.step();
}

fn submit(h: &mut Harness<'_, DesktopApp>, text: &str) {
    let state = h.state_mut().state_mut();
    state.composer = text.to_owned();
    state.actions.push(UiAction::Submit(text.to_owned()));
    h.step();
}

fn type_field(h: &mut Harness<'_, DesktopApp>, label: &str, text: &str) {
    use eframe::egui::{accesskit::Role, Event};
    until(h, label, |h| {
        h.query_by_role_and_label(Role::TextInput, label).is_some()
    });
    h.get_by_role_and_label(Role::TextInput, label).click();
    h.step();
    h.input_mut().events.push(Event::Text(text.to_owned()));
    h.step();
}

#[test]
fn projects_and_search_work_in_a_fresh_window_without_discarding_a_draft() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    ready(&mut h, 0);
    submit(&mut h, "Review the blueprints");
    ready(&mut h, 2);
    click(&mut h, "Chats");
    click(&mut h, "Set project for Review the blueprints");
    type_field(&mut h, "Project name", "  North   wing  ");
    click(&mut h, "Save project");
    until(&mut h, "project saved", |h| {
        h.query_by_label("Filter by project").is_some()
    });
    click(&mut h, "New chat");
    ready(&mut h, 0);
    submit(&mut h, "Check the garden");
    ready(&mut h, 2);
    drop(h);
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), served).await })
        .unwrap()
        .unwrap()
        .unwrap();
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    ready(&mut h, 0);
    h.state_mut().state_mut().composer = "Keep this unsent".into();
    click(&mut h, "Chats");
    click(&mut h, "Filter by project");
    click(&mut h, "Project · North wing");
    until(&mut h, "only the project chat", |h| {
        h.query_by_label("Open Review the blueprints").is_some()
            && h.query_by_label("Open Check the garden").is_none()
    });
    type_field(&mut h, "Search", "WÖRLD!");
    click(&mut h, "Find");
    until(&mut h, "reply is absent from titles and previews", |h| {
        h.query_by_label("No chats match. Clear the search or choose another project.")
            .is_some()
    });
    click(&mut h, "Find including messages");
    until(&mut h, "only the reply within the project matches", |h| {
        h.query_by_label("Match in a saved message").is_some()
            && h.query_by_label("Open Review the blueprints").is_some()
            && h.query_by_label("Open Check the garden").is_none()
    });
    click(&mut h, "Clear");
    click(&mut h, "Filter by project");
    click(&mut h, "All projects");
    until(&mut h, "both chats", |h| {
        h.query_by_label("Open Check the garden").is_some()
    });
    type_field(&mut h, "Search", "BLUEprints");
    click(&mut h, "Find");
    until(&mut h, "search result", |h| {
        h.query_by_label("Open Review the blueprints").is_some()
    });
    assert!(h.query_by_label("Open Check the garden").is_none());
    click(&mut h, "Clear");
    click(&mut h, "Set project for Check the garden");
    click(&mut h, "Existing projects");
    click(&mut h, "North wing");
    click(&mut h, "Save project");
    click(&mut h, "Set project for Check the garden");
    click(&mut h, "Remove from project");
    until(&mut h, "reloaded chat after removal", |h| {
        h.query_by_label("Open Check the garden").is_some()
    });
    click(&mut h, "Filter by project");
    click(&mut h, "Unassigned");
    until(&mut h, "only unassigned", |h| {
        h.query_by_label("Open Check the garden").is_some()
    });
    assert!(h.query_by_label("Open Review the blueprints").is_none());
    click(&mut h, "Back");
    assert_eq!(h.state_mut().state_mut().composer, "Keep this unsent");
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
fn a_saved_chat_reopens_in_a_fresh_window_and_continues_without_repeating_a_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let start = || runtime.block_on(start_gateway(&home, requests.clone()));
    let (addr, served) = start();
    let mut h = window(addr);
    let first = ready(&mut h, 0);
    submit(&mut h, "Wexler McGill case notes");
    assert_eq!(ready(&mut h, 2), first);
    click(&mut h, "Chats");
    until(&mut h, "saved row", |h| {
        h.query_by_label("Current chat Wexler McGill case notes")
            .is_some()
    });
    click(&mut h, "New chat");
    assert_ne!(ready(&mut h, 0), first);
    assert_eq!(requests.lock().unwrap().len(), 1);
    drop(h);
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), served).await })
        .unwrap()
        .unwrap()
        .unwrap();

    let (addr, _served) = start();
    let mut h = window(addr);
    assert_ne!(ready(&mut h, 0), first);
    click(&mut h, "Chats");
    click(&mut h, "Open Wexler McGill case notes");
    assert_eq!(ready(&mut h, 2), first);
    let previous = chat(&mut h).transcript;
    assert_eq!(previous[0].content, "Wexler McGill case notes");
    assert_eq!(previous[1].content, "Hello wörld!");
    assert_eq!(requests.lock().unwrap().len(), 1);
    submit(&mut h, "Add a date");
    assert_eq!(ready(&mut h, 4), first);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let context = requests[1]["messages"].to_string();
    assert_eq!(context.matches("Wexler McGill case notes").count(), 1);
    assert_eq!(context.matches("Add a date").count(), 1);
}

#[test]
fn a_match_before_the_visible_history_does_not_submit_another_prompt() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    let saved = ready(&mut h, 0);
    submit(&mut h, "Travel notes");
    assert_eq!(ready(&mut h, 2), saved);
    assert_eq!(chat(&mut h).transcript[1].content, "Hello wörld!");
    let db = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
    db.execute(
        "WITH RECURSIVE notes(n) AS (VALUES(3) UNION ALL SELECT n+1 FROM notes WHERE n<206)
         INSERT INTO messages(session_id, role, content, created_at, active)
         SELECT ?1, CASE n%2 WHEN 1 THEN 'user' ELSE 'assistant' END, 'Travel note ' || n,
                '2026-12-01T10:00:00+00:00', 1 FROM notes ORDER BY n",
        [&saved],
    )
    .unwrap();
    for (query, author, passage) in [
        ("WÖRLD!", "Saved message from the assistant", "Hello wörld!"),
        ("note 103", "Your saved message", "Travel note 103"),
        (
            "note 206",
            "Saved message from the assistant",
            "Travel note 206",
        ),
        ("WÖRLD!", "", "This match is no longer available."),
    ] {
        click(&mut h, "Chats");
        click(&mut h, "New chat");
        assert_ne!(ready(&mut h, 0), saved);
        click(&mut h, "Chats");
        until(&mut h, "saved conversation", |h| {
            h.query_by_label("Open Travel notes").is_some()
        });
        type_field(&mut h, "Search", query);
        click(&mut h, "Find");
        until(&mut h, "no ordinary hit", |h| {
            h.query_by_label("No chats match. Clear the search or choose another project.")
                .is_some()
        });
        click(&mut h, "Find including messages");
        until(&mut h, query, |h| {
            h.query_by_label("Match in a saved message").is_some()
                && h.query_by_label("Open Travel notes").is_some()
        });
        assert!(h.query_by_label(passage).is_none());
        // Editing the next search does not change the query behind this page.
        type_field(&mut h, "Search", " unsent edit");
        if author.is_empty() {
            // The search result is stale but the same chat can still be opened.
            assert_eq!(db.execute(
                "UPDATE messages SET content='Revised' WHERE session_id=?1 AND content='Hello wörld!'",
                [&saved],
            ).unwrap(), 1);
        }
        click(&mut h, "Open Travel notes");
        assert_eq!(ready(&mut h, 200), saved);
        let rows = chat(&mut h).transcript;
        assert_eq!(rows.first().unwrap().content, "Travel note 7");
        assert_eq!(rows.last().unwrap().content, "Travel note 206");
        assert!(!rows.iter().any(|m| m.content.contains("wörld!")));
        assert!(h.query_by_label(passage).is_none());
        h.state_mut().state_mut().composer = "Keep this draft".into();
        // Let the transcript scroll and composer layout settle before hit testing.
        h.run();
        click(&mut h, "Show match");
        until(&mut h, query, |h| h.query_by_label(passage).is_some());
        h.run();
        h.get_by_label("Hide match");
        if author.is_empty() {
            assert!(h.query_by_label("Hello wörld!").is_none());
        } else {
            h.get_by_label(author);
        }
        assert_eq!(chat(&mut h).transcript, rows);
        click(&mut h, "Hide match");
        h.run();
        assert!(h.query_by_label(passage).is_none());
        click(&mut h, "Chats");
        click(&mut h, "Clear");
        click(&mut h, "Back");
        assert_eq!(ready(&mut h, 200), saved);
        assert!(h.query_by_label("Show match").is_none());
        assert_eq!(h.state_mut().state_mut().composer, "Keep this draft");
        h.state_mut().state_mut().composer.clear();
        assert_eq!(requests.lock().unwrap().len(), 1);
    }
}

#[test]
fn a_second_window_finishing_a_turn_during_open_requires_a_fresh_snapshot() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    // A private launch admits one window. The child listener supports two
    // independent canonical clients against the same live sessions.
    let (listener, gateway) = runtime.block_on(super::configured_gateway(&home, requests.clone()));
    let addr = listener.local_addr().unwrap();
    let _served = runtime.spawn(hermes_desktop_gateway::serve_child(
        listener,
        secret(),
        gateway,
    ));
    let mut writer = window(addr);
    let id = ready(&mut writer, 0);
    submit(&mut writer, "Shared plans");
    ready(&mut writer, 2);
    let (mut reader, client) = window_and_client(addr);
    let current = ready(&mut reader, 0);
    assert_ne!(id, current);
    click(&mut reader, "Chats");
    click(&mut reader, "Open Shared plans");

    // A second read on this connection follows the cursor request. Hold
    // the reader's next frame until the other window has finished its turn.
    let mut fence = client.request::<Value>(
        "session.events.since",
        serde_json::json!({"session_id":id,"last_seen":u64::MAX}),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(reply) = fence.poll() {
            assert!(reply.unwrap()["latest_seq"].as_u64().unwrap() > 0);
            break;
        }
        assert!(Instant::now() < deadline, "no cursor reply");
        std::thread::sleep(Duration::from_millis(5));
    }
    submit(&mut writer, "One more detail");
    assert_eq!(ready(&mut writer, 4), id);
    until(&mut reader, "crossed snapshot refused", |h| {
        h.query_by_label("The saved chat changed whilst opening. Try opening it again.")
            .is_some()
    });
    assert!(
        matches!(chat(&mut reader).lifecycle, SessionLifecycle::Ready{session_id,..} if session_id==current)
    );
    assert!(chat(&mut reader).transcript.is_empty());
    click(&mut reader, "Open Shared plans");
    assert_eq!(ready(&mut reader, 4), id);
    let rows = chat(&mut reader).transcript;
    assert_eq!(rows[2].content, "One more detail");
    assert_eq!(rows[3].content, "Hello wörld!");
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
fn branching_at_an_earlier_reply_preserves_two_independent_histories() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    let parent = ready(&mut h, 0);
    submit(&mut h, "Outline the trip");
    ready(&mut h, 2);
    submit(&mut h, "Take the train");
    ready(&mut h, 4);
    let original = chat(&mut h).transcript;
    click(&mut h, "Chats");
    click(&mut h, "Branch from Outline the trip");
    click(&mut h, "Branch at reply 1");
    let child = ready(&mut h, 2);
    assert_ne!(child, parent);
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert_eq!(chat(&mut h).transcript[0].content, "Outline the trip");
    submit(&mut h, "Take the ferry");
    assert_eq!(ready(&mut h, 4), child);
    let context = requests.lock().unwrap()[2]["messages"].to_string();
    assert_eq!(context.matches("Outline the trip").count(), 1);
    assert_eq!(context.matches("Take the ferry").count(), 1);
    assert!(!context.contains("Take the train"));
    click(&mut h, "Chats");
    click(&mut h, "Open Outline the trip");
    assert_eq!(ready(&mut h, 4), parent);
    for (a, b) in chat(&mut h).transcript.iter().zip(&original) {
        assert_eq!(a.content, b.content);
        assert_eq!(a.role, b.role);
    }
    assert_eq!(requests.lock().unwrap().len(), 3);
}

#[test]
fn losing_the_branch_reply_and_navigating_away_does_not_duplicate_the_child() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    let parent = ready(&mut h, 0);
    submit(&mut h, "Blue notebook");
    ready(&mut h, 2);
    click(&mut h, "Chats");
    click(&mut h, "Branch from Blue notebook");
    click(&mut h, "Branch at reply 1");
    // A switch away before the next paint discards the outstanding reply.
    h.state_mut().state_mut().screen = Screen::Home;
    h.step();
    assert_eq!(ready(&mut h, 2), parent);
    click(&mut h, "Chats");
    until(&mut h, "committed child", |h| {
        if h.query_by_label("Open Branch at reply 1 · Blue notebook")
            .is_some()
        {
            return true;
        }
        if h.query_by_label("Current chat Blue notebook").is_some() {
            h.get_by_label("Refresh").click();
        }
        false
    });
    // This normal save replaces the stored row IDs. The retry belongs to the
    // old selection even though that selection no longer appears in the picker.
    click(&mut h, "Back");
    submit(&mut h, "Append to the original");
    assert_eq!(ready(&mut h, 4), parent);
    click(&mut h, "Chats");
    until(&mut h, "updated parent", |h| {
        h.query_by_label("Current chat Blue notebook").is_some()
    });
    click(&mut h, "New chat");
    assert_ne!(ready(&mut h, 0), parent);
    click(&mut h, "Chats");
    click(&mut h, "Branch from Blue notebook");
    click(&mut h, "Retry branch at reply 1");
    assert_ne!(ready(&mut h, 2), parent);
    click(&mut h, "Chats");
    until(&mut h, "selected branch", |h| {
        h.query_by_label("Current chat Branch at reply 1 · Blue notebook")
            .is_some()
    });
    assert!(h
        .query_by_label("Open Branch at reply 1 · Blue notebook")
        .is_none());
    assert!(h.query_by_label("Open Blue notebook").is_some());
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[test]
fn two_deliberate_branches_at_the_same_point_have_distinct_controls() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    ready(&mut h, 0);
    submit(&mut h, "Two routes");
    ready(&mut h, 2);
    let mut branch = || {
        click(&mut h, "Chats");
        click(&mut h, "Branch from Two routes");
        click(&mut h, "Branch at reply 1");
        ready(&mut h, 2)
    };
    let first = branch();
    let second = branch();
    assert_ne!(first, second);
    let (a, b) = if first < second { (1, 2) } else { (2, 1) };
    click(&mut h, "Chats");
    let title = "Branch at reply 1 · Two routes";
    until(&mut h, "both numbered branches", |h| {
        h.query_by_label(&format!("Current chat {title} ({b})"))
            .is_some()
            && h.query_by_label(&format!("Branch from {title} ({a})"))
                .is_some()
    });
    click(&mut h, &format!("Open {title} ({a})"));
    assert_eq!(ready(&mut h, 2), first);
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn a_tool_call_in_a_turn_reaches_the_chat_as_a_finished_call_under_its_reply() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let (addr, _served) = runtime.block_on(start_gateway(&home, requests.clone()));
    let mut h = window(addr);
    ready(&mut h, 0);
    submit(&mut h, super::TOOL_PROMPT);
    ready(&mut h, 2);
    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "the tool's result goes back once"
    );
    let transcript = chat(&mut h).transcript;
    assert!(transcript[0].tools.is_empty());
    let reply = &transcript[1];
    assert_eq!(reply.content, "Hello wörld!");
    let [call] = reply.tools.as_slice() else {
        panic!("expected one call, got {:?}", reply.tools);
    };
    assert_eq!(call.name, "todo");
    assert!(call.context.contains("desktop-e2e"), "{call:?}");
    let done =
        matches!(&call.outcome, reformed_desktop::chat::ToolOutcome::Done(s) if !s.is_empty());
    assert!(done, "{call:?}");
}

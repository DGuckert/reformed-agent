use super::*;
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

//! Branch from a saved answer, never a screen position. A normal save rewrites
//! the active rows, so the picker and the commit must agree on the physical row
//! and the entire copied prefix. Never replay a prompt to reconstruct history.
use std::collections::{HashSet, VecDeque};

use hermes_agent::SessionPersistence;
use hermes_core::ToolCall;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    history::{visible_words, MAX_TITLE_CHARS},
    valid_session_id, Handler, Request, RpcError, INVALID_PARAMS, SESSION_BUSY,
};

pub(super) const METHODS: &[(&str, Handler)] = &[
    ("session.branch_points", |r| Box::pin(list(r))),
    ("session.branch", |r| Box::pin(branch(r))),
];

const PAGE_SIZE: usize = 30;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    session_id: String,
    session_instance: Option<String>,
    before: Option<(i64, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    session_id: String,
    through_message_id: i64,
    prefix_sha256: String,
    request_id: String,
}

#[derive(Serialize)]
struct Point {
    through_message_id: i64,
    prefix_sha256: String,
    number: usize,
    question: String,
    answer: String,
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|c| c.is_ascii_hexdigit())
}

fn invalid() -> RpcError {
    (INVALID_PARAMS, "Invalid saved reply selection.".into())
}

fn stale() -> RpcError {
    (
        4090,
        "Saved reply changed. Refresh the conversation.".into(),
    )
}

fn unavailable<T>(_: T) -> RpcError {
    (5001, "Could not access saved conversations.".into())
}

pub(super) fn connection(store: &SessionPersistence) -> Result<Connection, RpcError> {
    store.ensure_db().map_err(unavailable)?;
    Connection::open_with_flags(store.db_path(), OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(unavailable)
}

pub(super) fn verify_instance(db: &Connection, id: &str, instance: &str) -> Result<(), RpcError> {
    let matches: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND desktop_instance=?2
         AND platform IN ('desktop','cli','tui') AND COALESCE(end_reason,'') <> 'compression')",
            params![id, instance],
            |row| row.get(0),
        )
        .map_err(unavailable)?;
    matches.then_some(()).ok_or_else(stale)
}

async fn list(req: Request) -> Result<Value, RpcError> {
    let input: List = serde_json::from_value(Value::Object(req.params)).map_err(|_| invalid())?;
    if !valid_session_id(&input.session_id)
        || input
            .before
            .as_ref()
            .is_some_and(|(n, digest)| *n <= 0 || !hex(digest, 64))
    {
        return Err(invalid());
    }
    tokio::task::yield_now().await;
    req.chat
        .with_store(move |store| {
            let db = connection(&store)?;
            let through = input.before.as_ref().map_or(i64::MAX, |(n, _)| *n);
            let mut rows = points(&db, &input.session_id, through).map_err(unavailable)?;
            if let Some(instance) = &input.session_instance {
                verify_instance(&db, &input.session_id, instance)?;
            }
            // Verify the cursor in the same read as its predecessors. A rewind
            // can remove the boundary even while older answers still exist.
            if let Some((id, digest)) = input.before {
                if rows
                    .pop_back()
                    .is_none_or(|p| p.through_message_id != id || p.prefix_sha256 != digest)
                    || rows.is_empty()
                {
                    return Err(stale());
                }
            }
            let more = rows.len() > PAGE_SIZE;
            let answers: Vec<_> = rows.into_iter().rev().take(PAGE_SIZE).collect();
            let next = answers
                .last()
                .filter(|_| more)
                .map(|p| (p.through_message_id, &p.prefix_sha256));
            Ok(json!({"session_id": input.session_id, "points": answers, "next_before": next}))
        })
        .await
        .map_err(unavailable)?
}

async fn branch(req: Request) -> Result<Value, RpcError> {
    // The method table checks create and the source binding. Reading the parent
    // also requires session read. A restricted caller cannot own a new child.
    req.conn.authorize("session.resume", &req.params)?;
    if req.conn.auth_gate.caller().allowed_sessions.is_some() {
        return Err((
            -32003,
            "Cannot create a chat outside the permitted conversations.".into(),
        ));
    }
    let input: Selection =
        serde_json::from_value(Value::Object(req.params)).map_err(|_| invalid())?;
    if !valid_session_id(&input.session_id)
        || input.through_message_id <= 0
        || !hex(&input.prefix_sha256, 64)
        || !hex(&input.request_id, 32)
    {
        return Err(invalid());
    }
    // A request the connection answers busy must not leave a background write.
    tokio::task::yield_now().await;
    let chat = req.chat.clone();
    req.chat.write_store(move |store| {
        let mut db = connection(&store)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(unavailable)?;
        // The profile owns both the session database and its receipts. A lost
        // reply is recoverable even after the parent was subsequently edited.
        let key = format!("desktop.branch.{}", input.request_id);
        let receipt: Option<String> = tx.query_row(
            "SELECT value FROM state_meta WHERE key = ?1", [&key], |row| row.get(0)
        ).optional().map_err(unavailable)?;
        let parent = &input.session_id;
        let through = input.through_message_id;
        let selection = json!([parent, through, input.prefix_sha256]);
        if let Some(raw) = receipt {
            let (prior, child, instance): (Value, String, String) =
                serde_json::from_str(&raw).map_err(unavailable)?;
            if prior != selection || !valid_session_id(&child) {
                return Err(invalid());
            }
            verify_instance(&tx, &child, &instance)?;
            return Ok(json!({"branched_session_id": child, "session_instance": instance}));
        }
        let live = chat.lock_sessions().get(parent).cloned();
        if let Some(session) = live {
            let ((running, _, _), pending) = session.status(parent);
            if running || !pending.is_empty() {
                return Err((SESSION_BUSY, "Wait for the current turn to finish.".into()));
            }
        }
        let point = points(&tx, parent, through).map_err(unavailable)?
            .pop_back().filter(|p| p.through_message_id == through && p.prefix_sha256 == input.prefix_sha256)
            .ok_or_else(stale)?;
        let child = uuid::Uuid::new_v4().to_string();
        let title: String = format!("Branch at reply {} · {}", point.number, point.question)
            .chars().take(MAX_TITLE_CHARS).collect();
        let now = hermes_core::time::now_rfc3339();
        // No system prompt, host privileges, approvals, live defaults or tool
        // executions are inherited. Tool calls and their results are history.
        tx.execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, title, parent_session_id, desktop_project)
             SELECT ?1, 'desktop', ?2, ?2, ?3, id, desktop_project FROM sessions WHERE id=?4",
            params![child, now, title, parent]
        ).map_err(unavailable)?;
        let count = tx.execute(
            "INSERT INTO messages (session_id, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at, active)
             SELECT ?1, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at, 1
             FROM messages WHERE session_id = ?2 AND id <= ?3 AND active = 1 AND role <> 'system' ORDER BY id",
            params![child, parent, through]
        ).map_err(unavailable)?;
        let lineage = json!({"_branched_from": parent, "_fork_after_row_id": tx.last_insert_rowid()}).to_string();
        let instance: String = tx.query_row(
            "UPDATE sessions SET message_count=?1, model_config=?2 WHERE id=?3 RETURNING desktop_instance",
            params![count as i64, lineage, child], |row| row.get(0)
        ).map_err(unavailable)?;
        tx.execute("INSERT INTO state_meta (key,value) VALUES (?1,?2)", params![key, json!([selection, child, instance]).to_string()]).map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        Ok(json!({"branched_session_id": child, "session_instance": instance}))
    }).await.map_err(unavailable)?
}

fn preview(text: &str) -> String {
    visible_words(&text.chars().take(180).collect::<String>())
}

/// Scan one consistent snapshot. Retain a page, its cursor and one lookahead. Stop
/// before any missing, malformed or orphaned tool exchange, never partway through it.
fn points(db: &Connection, parent: &str, through: i64) -> rusqlite::Result<VecDeque<Point>> {
    let mut stmt = db.prepare(
        "SELECT m.id, m.role, m.content, m.tool_call_id, m.name, m.tool_calls, m.reasoning_content, m.created_at, s.desktop_instance
         FROM messages m JOIN sessions s ON s.id = m.session_id
         WHERE m.session_id = ?1 AND m.id <= ?2 AND m.active = 1
           AND s.platform IN ('desktop', 'cli', 'tui') AND COALESCE(s.end_reason,'') <> 'compression'
         ORDER BY m.id"
    )?;
    let mut rows = stmt.query(params![parent, through])?;
    let mut result = VecDeque::new();
    let mut digest = Sha256::new();
    digest.update((parent.len() as u64).to_be_bytes());
    digest.update(parent.as_bytes());
    let mut pending = HashSet::new();
    let mut question = None;
    let mut number = 0;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let role: String = row.get(1)?;
        let content: Option<String> = row.get(2)?;
        let tool_id: Option<String> = row.get(3)?;
        let calls: Option<String> = row.get(5)?;
        digest.update(id.to_be_bytes());
        // Length-prefix nullable fields so adjacent values cannot alias.
        for col in 1..=8 {
            let bytes = row
                .get_ref(col)?
                .as_bytes_or_null()
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            digest.update(bytes.map_or(u64::MAX, |v| v.len() as u64).to_be_bytes());
            digest.update(bytes.unwrap_or_default());
        }
        if role == "tool" {
            if !tool_id.is_some_and(|id| pending.remove(&id)) {
                break;
            }
            continue;
        }
        if !pending.is_empty() {
            break;
        }
        let text = content.as_deref().unwrap_or_default();
        match role.as_str() {
            "system" => continue,
            // An interrupted prompt can be followed by another prompt. Do
            // not present the later answer as a complete prefix in that case.
            "user" if question.is_none() => question = Some(preview(text)),
            "assistant" => {
                if let Some(raw) = calls {
                    let Ok(calls) = serde_json::from_str::<Vec<ToolCall>>(&raw) else {
                        break;
                    };
                    if calls
                        .into_iter()
                        .any(|call| call.id.is_empty() || !pending.insert(call.id))
                    {
                        break;
                    }
                }
                if !pending.is_empty() || text.trim().is_empty() {
                    continue;
                }
                let Some(prompt) = question.take() else {
                    continue;
                };
                number += 1;
                if result.len() > PAGE_SIZE + 1 {
                    result.pop_front();
                }
                result.push_back(Point {
                    through_message_id: id,
                    prefix_sha256: format!("{:x}", digest.clone().finalize()),
                    number,
                    question: prompt,
                    answer: preview(text),
                });
            }
            _ => break,
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;

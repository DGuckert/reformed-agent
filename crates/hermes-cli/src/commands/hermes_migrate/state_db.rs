//! Hermes `state.db` read as the records `hermes sessions export` writes.
//!
//! The database is opened read-only and `immutable`, which takes no lock and
//! creates or writes no sidecar file in the Hermes home. Unapplied journal or
//! WAL changes are refused, as only Hermes can apply them.
//! Errors name a session and a fixed reason, never a stored value.

use std::collections::HashSet;

use hermes_core::AgentError;
pub(super) use hermes_tools::backends::attached_home::open_state_db as open;
use hermes_tools::backends::attached_home::state_db_failure as failure;
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::super::hermes_history::{safe_session_id, ExportSession, SessionImporter};

/// Session columns the export record carries, in order; `system_prompt` follows.
const SESSION_FIELDS: [&str; 10] = [
    "id",
    "started_at",
    "ended_at",
    "end_reason",
    "last_activity_at",
    "parent_session_id",
    "title",
    "model",
    "model_config",
    "source",
];
/// Message columns the conversion reads.
const MESSAGE_FIELDS: [&str; 8] = [
    "role",
    "content",
    "tool_call_id",
    "tool_calls",
    "tool_name",
    "reasoning_content",
    "timestamp",
    "active",
];
/// Hermes marks JSON-encoded message content with this prefix.
const CONTENT_JSON_PREFIX: &str = "\u{0}json:";

fn columns(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = statement.query_map([], |row| row.get::<_, String>(1))?;
    names.collect()
}

fn value(value: ValueRef<'_>) -> Result<Value, &'static str> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            .ok_or("a number that is not finite")?,
        ValueRef::Text(text) => Value::String(
            std::str::from_utf8(text)
                .map_err(|_| "text that is not UTF-8")?
                .to_string(),
        ),
        ValueRef::Blob(_) => return Err("a binary value"),
    })
}

/// A message row as `_row_to_message_dict` gives it: JSON-encoded content
/// decoded (kept raw when it does not parse) and `tool_calls` parsed, `[]`
/// when invalid.
fn message(row: &rusqlite::Row<'_>, names: &[&str]) -> Result<Value, &'static str> {
    let mut fields = Map::new();
    for (index, name) in names.iter().enumerate() {
        let mut field = value(row.get_ref(index).map_err(|_| "an unreadable column")?)?;
        match (*name, &field) {
            ("content", Value::String(text)) => {
                if let Some(encoded) = text.strip_prefix(CONTENT_JSON_PREFIX) {
                    if let Ok(decoded) = serde_json::from_str(encoded) {
                        field = decoded;
                    }
                }
            }
            ("tool_calls", Value::String(text)) if !text.is_empty() => {
                field = serde_json::from_str(text).unwrap_or_else(|_| Value::Array(Vec::new()));
            }
            _ => {}
        }
        fields.insert((*name).to_string(), field);
    }
    Ok(Value::Object(fields))
}

/// The sessions query for the columns this `state.db` has, with each
/// session's system prompt from `system_prompts` where Hermes keeps it there.
fn sessions_query(tx: &Connection, session_columns: &HashSet<String>) -> rusqlite::Result<String> {
    let prompts: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'system_prompts')",
        [],
        |row| row.get(0),
    )?;
    let session_field = |name: &str| {
        if session_columns.contains(name) {
            format!("s.{name}")
        } else {
            "NULL".into()
        }
    };
    let joined = prompts && session_columns.contains("system_prompt_hash");
    let prompt = match (joined, session_columns.contains("system_prompt")) {
        (true, true) => "COALESCE(sp.prompt, s.system_prompt)",
        (true, false) => "sp.prompt",
        (false, true) => "s.system_prompt",
        (false, false) => "NULL",
    };
    Ok(format!(
        "SELECT {}, {prompt} FROM sessions s{} ORDER BY s.id",
        SESSION_FIELDS.map(session_field).join(", "),
        if joined {
            " LEFT JOIN system_prompts sp ON sp.hash = s.system_prompt_hash"
        } else {
            ""
        }
    ))
}

/// The sessions and messages queries, and the message fields the second
/// reads; a `state.db` without the columns Hermes always writes is refused.
fn queries(tx: &Connection) -> Result<(String, String, Vec<&'static str>), AgentError> {
    let unreadable = |error: rusqlite::Error| AgentError::Config(failure(&error));
    let session_columns = columns(tx, "sessions").map_err(unreadable)?;
    let message_columns = columns(tx, "messages").map_err(unreadable)?;
    if !["id", "started_at"]
        .iter()
        .all(|name| session_columns.contains(*name))
        || !["session_id", "role", "timestamp"]
            .iter()
            .all(|name| message_columns.contains(*name))
    {
        return Err(AgentError::Config(
            "could not be read: it lacks the session or message columns Hermes writes".into(),
        ));
    }
    let sessions_sql = sessions_query(tx, &session_columns).map_err(unreadable)?;
    let message_names: Vec<&str> = MESSAGE_FIELDS
        .into_iter()
        .filter(|name| message_columns.contains(*name))
        .collect();
    let messages_sql = format!(
        "SELECT {} FROM messages WHERE session_id = ?1 ORDER BY rowid",
        message_names.join(", ")
    );
    Ok((sessions_sql, messages_sql, message_names))
}

/// A session row and its messages as an export record.
fn session(
    row: &rusqlite::Row<'_>,
    id: &str,
    messages: &mut rusqlite::Statement<'_>,
    message_names: &[&str],
    invalid: &dyn Fn(&str) -> AgentError,
) -> Result<ExportSession, AgentError> {
    let unreadable = |error: rusqlite::Error| AgentError::Config(failure(&error));
    let mut record = Map::new();
    for (index, name) in SESSION_FIELDS
        .iter()
        .chain(["system_prompt"].iter())
        .enumerate()
    {
        let field = value(row.get_ref(index).map_err(unreadable)?).map_err(invalid)?;
        record.insert((*name).to_string(), field);
    }
    let mut transcript = Vec::new();
    let mut message_rows = messages.query([id]).map_err(unreadable)?;
    while let Some(message_row) = message_rows.next().map_err(unreadable)? {
        transcript.push(message(message_row, message_names).map_err(invalid)?);
    }
    record.insert("messages".into(), Value::Array(transcript));
    serde_json::from_value(Value::Object(record)).map_err(|_| invalid("invalid session record"))
}

/// Feeds every session to `importer` in one read transaction and returns the
/// number of message rows that belong to no session.
pub(super) fn read(
    conn: &Connection,
    importer: &mut SessionImporter<'_>,
) -> Result<usize, AgentError> {
    let unreadable = |error: rusqlite::Error| AgentError::Config(failure(&error));
    let tx = conn.unchecked_transaction().map_err(unreadable)?;
    let (sessions_sql, messages_sql, message_names) = queries(&tx)?;
    let mut sessions = tx.prepare(&sessions_sql).map_err(unreadable)?;
    let mut messages = tx.prepare(&messages_sql).map_err(unreadable)?;
    let mut rows = sessions.query([]).map_err(unreadable)?;
    let mut position = 0;
    while let Some(row) = rows.next().map_err(unreadable)? {
        position += 1;
        let id = match row.get_ref(0).map_err(unreadable)? {
            ValueRef::Text(id) => std::str::from_utf8(id).ok().map(str::to_string),
            _ => None,
        };
        let label = id
            .clone()
            .filter(|id| safe_session_id(id))
            .unwrap_or_else(|| format!("#{position}"));
        let invalid = |reason: &str| AgentError::Config(format!("session {label}: {reason}"));
        let id = id.ok_or_else(|| invalid("invalid session ID"))?;
        let exported = session(row, &id, &mut messages, &message_names, &invalid)?;
        importer.add(exported, &invalid)?;
    }
    let orphans: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM messages m WHERE NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = m.session_id)",
            [],
            |row| row.get(0),
        )
        .map_err(unreadable)?;
    Ok(usize::try_from(orphans).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_values_are_refused() {
        assert_eq!(value(ValueRef::Blob(b"x")).unwrap_err(), "a binary value");
    }

    #[test]
    fn read_covers_system_prompt_variants_and_non_text_session_id() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE system_prompts (hash TEXT PRIMARY KEY, prompt TEXT);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL, system_prompt_hash TEXT);
             CREATE TABLE messages (session_id TEXT, role TEXT, content TEXT, timestamp REAL);
             INSERT INTO system_prompts VALUES ('h1', 'be helpful');
             INSERT INTO sessions VALUES ('s1', 1700000000.0, 'h1');
             INSERT INTO messages VALUES ('s1', 'user', 'hi', 1700000001.0);",
        )
        .unwrap();
        let mut importer = SessionImporter::new(None);
        assert_eq!(read(&conn, &mut importer).unwrap(), 0);
        assert_eq!(importer.summary.sessions, 1);

        let conn2 = Connection::open_in_memory().unwrap();
        conn2
            .execute_batch(
                "CREATE TABLE sessions (id, started_at REAL);
                 CREATE TABLE messages (session_id TEXT, role TEXT, content TEXT, timestamp REAL);
                 INSERT INTO sessions VALUES (123, 1700000000.0);",
            )
            .unwrap();
        let mut importer2 = SessionImporter::new(None);
        let err = read(&conn2, &mut importer2).unwrap_err();
        assert!(err.to_string().contains("invalid session ID"), "{err}");
    }
}

//! Projects are profile-local labels on saved conversations. They never select
//! an execution directory, alter tools or grant access to another conversation.
use hermes_agent::{session_persistence::PREVIEW_CHARS, SessionListing};
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    branch::connection, history::visible_words, session_list::entry, valid_session_id, Chat,
    Handler, Request, RpcError, INVALID_PARAMS, MAX_SESSION_ID,
};
use crate::rpc_authorize::RpcAuthGate;

pub(super) const METHODS: &[(&str, Handler)] = &[
    ("session.project.set", |r| Box::pin(assign(r))),
    ("session.organize", |r| Box::pin(organize(r))),
];

const NAME_PAGE: usize = 30;
// Original timestamp text and ID, exactly as SQLite sorts them. A project
// move or a deletion on a previous page must not skip the next chat.
type Cursor = (String, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Browse {
    #[serde(default)]
    query: String,
    #[serde(default)]
    search_messages: bool,
    // None means all projects, the empty string means unassigned.
    project: Option<String>,
    after_project: Option<String>,
    before: Option<Cursor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    session_id: String,
    session_instance: String,
    previous: String,
    project: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    session_id: String,
    session_instance: String,
    revision: i64,
    action: String,
}

fn invalid() -> RpcError {
    (INVALID_PARAMS, "Invalid saved chat request.".into())
}

fn failed<T>(_: T) -> RpcError {
    (5000, "Could not access the saved chat list.".into())
}

fn cursor_timestamp_within_limit(at: &str) -> bool {
    at.len() <= 100
}

fn valid_name(text: &str) -> bool {
    text.chars().count() <= 64 && visible_words(text) == text
}

// Apply the same visibility rules before selecting names, counting matches or
// returning a cursor. The JSON array is a bound parameter, never a SQL fragment.
const VISIBLE: &str = "
    FROM sessions s
    WHERE (?1 IS NULL OR s.id IN (SELECT value FROM json_each(?1)))
      AND s.platform IN ('cli','tui','desktop') AND COALESCE(s.end_reason,'') <> 'compression'
      AND length(s.id) BETWEEN 1 AND ?2 AND instr(s.id, char(0))=0
      AND s.id NOT GLOB '*[^A-Za-z0-9_-]*'
      AND EXISTS (SELECT 1 FROM messages m WHERE m.session_id=s.id AND m.active=1 AND m.role='user')";

pub(super) async fn list(
    chat: &Chat,
    gate: &RpcAuthGate,
    options: Value,
    view: Option<&Value>,
    limit: usize,
    offset: usize,
) -> Result<Value, RpcError> {
    let browse: Browse = serde_json::from_value(options).map_err(|_| invalid())?;
    // Older engines ignore this top-level option. Echo it even for an empty
    // store so the desktop never labels an unfiltered list as the archive.
    let view = match view {
        None => None,
        Some(value) => match value.as_str() {
            Some("active") => Some("active"),
            Some("pinned") => Some("pinned"),
            Some("archived") => Some("archived"),
            _ => return Err(invalid()),
        },
    };
    if browse.query.chars().count() > 128
        || (browse.search_messages
            && (view.is_none() || browse.query.trim().is_empty() || browse.after_project.is_some()))
        || browse.before.is_some() != (offset != 0)
        || offset.checked_add(limit).is_none()
        || (browse.after_project.is_some() && offset != 0)
        || browse.before.as_ref().is_some_and(|(at, id)| {
            !valid_session_id(id)
                || !cursor_timestamp_within_limit(at)
                || hermes_core::time::parse_rfc3339(at).is_none()
        })
        || browse
            .project
            .as_deref()
            .is_some_and(|name| !valid_name(name))
        || browse
            .after_project
            .as_deref()
            .is_some_and(|name| name.is_empty() || !valid_name(name))
    {
        return Err(invalid());
    }
    let allowed = gate
        .caller()
        .allowed_sessions
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(failed)?;
    chat.with_store(move |store| {
        let mut out = json!({});
        if let Some(name) = view {
            out["chat_view"] = name.into();
            // Acknowledge the mode even on an empty browser page.
            out["search_messages"] = browse.search_messages.into();
        }
        if !store.db_path().try_exists().map_err(failed)? {
            out["sessions"] = json!([]);
            out["next_offset"] = Value::Null;
            out["projects"] = json!([]);
            out["next_project"] = Value::Null;
            return Ok(out);
        }
        let mut db = connection(&store)?;
        let tx = db.transaction().map_err(failed)?;
        if offset == 0 {
            let (names, more) = names(
                &tx,
                allowed.as_deref(),
                browse.after_project.as_deref().unwrap_or_default(),
            )
            .map_err(failed)?;
            out["projects"] = json!(names);
            out["next_project"] = json!(more);
        }
        if browse.after_project.is_none() {
            let page = matches(&tx, allowed.as_deref(), browse, view, limit).map_err(failed)?;
            out["sessions"] = Value::Array(page.sessions);
            out["next_offset"] = json!(page.next.as_ref().map(|_| offset + limit));
            out["next_cursor"] = json!(page.next);
            if page.incomplete {
                out["search_incomplete"] = true.into();
            }
        }
        Ok(out)
    })
    .await
    .map_err(failed)?
}

fn names(
    db: &Connection,
    allowed: Option<&str>,
    after: &str,
) -> rusqlite::Result<(Vec<String>, Option<String>)> {
    let mut stmt = db.prepare(&format!(
        "SELECT DISTINCT s.desktop_project {VISIBLE}
         AND s.desktop_project > ?3 AND length(s.desktop_project) <= 64
         ORDER BY s.desktop_project"
    ))?;
    let mut rows = stmt.query(params![allowed, MAX_SESSION_ID as i64, after])?;
    let mut names = Vec::new();
    while let Some(row) = rows.next()? {
        let Ok(name) = row.get::<_, String>(0) else {
            continue;
        };
        if !valid_name(&name) {
            continue;
        }
        if names.len() == NAME_PAGE {
            let next = names.last().cloned();
            return Ok((names, next));
        }
        names.push(name);
    }
    Ok((names, None))
}

#[derive(Default)]
struct Matches {
    sessions: Vec<Value>,
    next: Option<Cursor>,
    incomplete: bool,
}

// Cap both text and short rows per request. Charge at least 1 KiB for each
// message so even a history of empty replies is bounded to 16,384 rows.
const SEARCH_BYTES: usize = 16 * 1024 * 1024;
const SEARCH_TEXT: &str =
    "SELECT CASE WHEN octet_length(content) > ?2 THEN NULL ELSE COALESCE(content,'') END
     FROM messages WHERE session_id=?1 AND active=1 AND role IN ('user','assistant')
     ORDER BY id DESC";

// None means the remainder of this chat did not fit. Read only the same
// roles and content as history(), never tool arguments or reasoning.
fn message_match(
    stmt: &mut rusqlite::Statement<'_>,
    id: &str,
    query: &str,
    left: &mut usize,
) -> rusqlite::Result<Option<bool>> {
    let mut rows = stmt.query(params![id, *left as i64])?;
    while let Some(row) = rows.next()? {
        let Ok(text) = row.get_ref(0)?.as_str() else {
            return Ok(None);
        };
        let Some(remaining) = left.checked_sub(text.len().max(1024)) else {
            return Ok(None);
        };
        *left = remaining;
        if text.to_lowercase().contains(query) {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

fn matches(
    db: &Connection,
    allowed: Option<&str>,
    browse: Browse,
    view: Option<&str>,
    limit: usize,
) -> rusqlite::Result<Matches> {
    let mut stmt = db.prepare(&format!(
        "SELECT s.id, s.title, s.platform, s.created_at, s.updated_at, s.message_count,
                (SELECT substr(ltrim(m.content, ' ' || char(9,10,13)),1,?3)
                   FROM messages m WHERE m.session_id=s.id AND m.active=1 AND m.role='user'
                   ORDER BY m.id LIMIT 1), s.desktop_project, s.desktop_instance,
                s.desktop_pinned, s.desktop_archived, s.desktop_revision
         {VISIBLE} AND (?4 IS NULL OR COALESCE(s.desktop_project,'') = ?4)
         AND (?5 IS NULL OR (s.created_at,s.id) < (?5,?6))
         AND (?7 IS NULL OR (?7='active' AND s.desktop_archived=0)
              OR (?7='pinned' AND s.desktop_archived=0 AND s.desktop_pinned=1)
              OR (?7='archived' AND s.desktop_archived=1))
         ORDER BY s.created_at DESC, s.id DESC"
    ))?;
    let query = browse.query.trim().to_lowercase();
    let args = params![
        allowed,
        MAX_SESSION_ID as i64,
        PREVIEW_CHARS,
        browse.project,
        browse.before.as_ref().map(|v| &v.0),
        browse.before.as_ref().map(|v| &v.1),
        view
    ];
    let mut rows = stmt.query(args)?;
    let mut page = Matches::default();
    let mut left = SEARCH_BYTES;
    let mut messages = browse
        .search_messages
        .then(|| db.prepare(SEARCH_TEXT))
        .transpose()?;
    while let Some(row) = rows.next()? {
        let Some(mut item) = SessionListing::try_from(row).ok().and_then(entry) else {
            continue;
        };
        let project: Option<String> = row.get(7)?;
        item["project"] = json!(project.filter(|name| valid_name(name)).unwrap_or_default());
        item["session_instance"] = row.get::<_, String>(8)?.into();
        let cursor = || -> rusqlite::Result<Cursor> { Ok((row.get(3)?, row.get(0)?)) };
        // Compare the visible preview. Use Unicode lowercase and literal
        // punctuation, including SQL wildcard characters such as % and _.
        if !query.is_empty()
            && !["title", "preview", "id", "source", "project"]
                .iter()
                .any(|key| {
                    item[*key]
                        .as_str()
                        .is_some_and(|text| text.to_lowercase().contains(&query))
                })
        {
            let Some(scan) = messages.as_mut() else {
                continue;
            };
            match message_match(scan, &row.get::<_, String>(0)?, &query, &mut left)? {
                Some(true) => item["message_match"] = true.into(),
                Some(false) => {
                    page.next = Some(cursor()?);
                    continue;
                }
                // Retry this chat with a fresh budget on the next page. If
                // it alone is too large, report the gap and advance past it.
                None => {
                    if page.next.is_none() {
                        page.incomplete = true;
                        let skipped = cursor()?;
                        if rows.next()?.is_some() {
                            page.next = Some(skipped);
                        }
                    }
                    return Ok(page);
                }
            }
        }
        if page.sessions.len() == limit {
            return Ok(page);
        }
        if view.is_some() {
            item["organisation"] = json!({
                "pinned":row.get::<_, bool>(9)?,
                "archived":row.get::<_, bool>(10)?,
                "revision":row.get::<_, i64>(11)?,
            });
        }
        page.sessions.push(item);
        if messages.is_some() || page.sessions.len() == limit {
            page.next = Some(cursor()?);
        }
    }
    page.next = None;
    Ok(page)
}

const EDITABLE: &str = "WHERE id=?1 AND desktop_instance=?2
    AND platform IN ('cli','tui','desktop') AND COALESCE(end_reason,'') <> 'compression'
    AND EXISTS (SELECT 1 FROM messages m WHERE m.session_id=?1 AND m.active=1 AND m.role='user')";

async fn assign(req: Request) -> Result<Value, RpcError> {
    req.conn.authorize("session.resume", &req.params)?;
    let input: Assignment =
        serde_json::from_value(Value::Object(req.params)).map_err(|_| invalid())?;
    if !valid_session_id(&input.session_id)
        || !valid_name(&input.previous)
        || !valid_name(&input.project)
    {
        return Err(invalid());
    }
    tokio::task::yield_now().await;
    req.chat
        .write_store(move |store| {
            let db = connection(&store)?;
            let count = db
                .execute(
                    &format!(
                        "UPDATE sessions SET desktop_project=NULLIF(?3,'')
             {EDITABLE} AND COALESCE(desktop_project,'') IN (?4,?3)"
                    ),
                    params![
                        input.session_id,
                        input.session_instance,
                        input.project,
                        input.previous
                    ],
                )
                .map_err(failed)?;
            if count != 1 {
                return Err((
                    4091,
                    "The chat or project changed. Refresh and try again.".into(),
                ));
            }
            Ok(json!({"session_id":input.session_id, "project":input.project}))
        })
        .await
        .map_err(failed)?
}

async fn organize(req: Request) -> Result<Value, RpcError> {
    req.conn.authorize("session.resume", &req.params)?;
    let input: Change = serde_json::from_value(Value::Object(req.params)).map_err(|_| invalid())?;
    if !valid_session_id(&input.session_id) || !(0..i64::MAX).contains(&input.revision) {
        return Err(invalid());
    }
    let (pin, archive) = match input.action.as_str() {
        "pin" => (Some(true), None),
        "unpin" => (Some(false), None),
        "archive" => (None, Some(true)),
        "restore" => (None, Some(false)),
        _ => return Err(invalid()),
    };
    tokio::task::yield_now().await;
    req.chat
        .write_store(move |store| {
            // Compare the version as well as the instance. A second window may
            // have restored the original flags since this row was displayed.
            let count = connection(&store)?
                .execute(
                    &format!(
                        "UPDATE sessions SET desktop_pinned=COALESCE(?3,desktop_pinned),
                 desktop_archived=COALESCE(?4,desktop_archived), desktop_revision=desktop_revision+1
             {EDITABLE} AND desktop_revision=?5
               AND ((desktop_archived=0 AND desktop_pinned<>?3) OR desktop_archived<>?4)"
                    ),
                    params![
                        input.session_id,
                        input.session_instance,
                        pin,
                        archive,
                        input.revision
                    ],
                )
                .map_err(failed)?;
            if count != 1 {
                return Err((
                    4090,
                    "The saved chat changed. Refresh and try again.".into(),
                ));
            }
            Ok(
                json!({"session_id":input.session_id,"session_instance":input.session_instance,
            "revision":input.revision+1,"action":input.action}),
            )
        })
        .await
        .map_err(failed)?
}

#[cfg(test)]
mod tests;

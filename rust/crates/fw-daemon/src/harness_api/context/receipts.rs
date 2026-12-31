//! A lookup is a user request against the admitted transcript, never a model tool.
//! The per-request FTS projection dies with the connection. No durable copy,
//! global RAG search, or independent retention/deletion lifecycle.
use super::*;
use crate::threads::{ThreadMessage, project_assignment};
use chrono::{DateTime, Utc};
use rusqlite::Connection;

const RETENTION_HOURS: i64 = 24;
const MAX_QUERY_BYTES: usize = 256;
const MAX_LINES: usize = 8;
const MAX_RESULT_BYTES: usize = 3500;
/// Wall-clock interrupt budget for in-memory `/receipt` FTS5 searches.
const RECEIPT_SEARCH_DEADLINE_MS: u64 = 250;

pub(super) fn is_output(m: &ThreadMessage) -> bool {
    m.role == "assistant"
        && matches!(
            m.kind.as_deref(),
            Some("tool_output" | "tool_result" | "command_output" | "command")
        )
}

fn allowed(thread: &ThreadRecord, m: &ThreadMessage) -> bool {
    let Some(project) = thread.project_id.as_deref() else {
        return false;
    };
    if thread.archived || m.partial || !is_output(m) {
        return false;
    }
    match m.metadata.as_ref().and_then(|v| v.get("project_id")) {
        Some(id) => id.as_str() == Some(project),
        None => {
            thread.role.as_deref() == Some(crate::threads::PROJECT_FEED_ROLE)
                && crate::threads::canonical_project_thread_id(project)
                    .is_ok_and(|id| id == thread.id)
        }
    }
}

fn fresh(m: &ThreadMessage, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(&m.created_at).is_ok_and(|ts| {
        let age = now.signed_duration_since(ts);
        age >= chrono::Duration::zero() && age < chrono::Duration::hours(RETENTION_HOURS)
    })
}

pub(super) fn authorize(
    store: &ThreadStore,
    thread: &ThreadRecord,
    provider: &str,
) -> Result<(), Response> {
    let permitted = store
        .project_assignment(thread.project_id.as_deref())
        .map_err(|_| error(503, "invalid_project_assignment"))?;
    if thread.archived
        || thread.project_id.is_none()
        || permitted.is_some_and(|ids| !project_assignment::permits(&ids, provider))
    {
        return Err(error(403, "tool_output_forbidden"));
    }
    Ok(())
}

pub(super) fn inline(thread: &ThreadRecord, m: &ThreadMessage) -> Result<String, Response> {
    if !allowed(thread, m) {
        return Err(error(403, "tool_output_forbidden"));
    }
    let stderr = m.metadata.as_ref().and_then(|v| v["stderr"].as_str());
    Ok(json!({"untrusted_tool_output":redact_text(&m.content),
        "stderr":stderr.map(redact_text)})
    .to_string())
}

pub(super) fn receipt(m: &ThreadMessage, now: DateTime<Utc>) -> String {
    let fields = m.metadata.as_ref().unwrap_or(&Value::Null);
    tool_receipt(
        &m.content,
        fields["tool"].as_str().unwrap_or("command"),
        fields["exit_status"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok()),
        fields["verdict"].as_str(),
        fresh(m, now).then_some(m.id.as_str()),
        fields["stderr"].as_str(),
    )
}

/// Index only the selected output, after whole-block redaction (including multiline secrets).
/// Line numbers refer to the redacted view. Never send raw FTS syntax to SQLite.
fn search(text: &str, sql: &str, arg: &str) -> rusqlite::Result<Vec<Value>> {
    search_with_deadline(
        text,
        sql,
        arg,
        std::time::Instant::now() + std::time::Duration::from_millis(RECEIPT_SEARCH_DEADLINE_MS),
    )
}

fn search_with_deadline(
    text: &str,
    sql: &str,
    arg: &str,
    deadline: std::time::Instant,
) -> rusqlite::Result<Vec<Value>> {
    let mut db = Connection::open_in_memory()?;
    crate::rag_sqlite::reset_deadline(&mut db, deadline).ok_or_else(|| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
            Some("receipt search deadline exceeded".to_owned()),
        )
    })?;
    db.execute_batch("PRAGMA temp_store=MEMORY; CREATE VIRTUAL TABLE lines USING fts5(body)")?;
    let tx = db.transaction()?;
    {
        let mut put = tx.prepare("INSERT INTO lines(rowid,body) VALUES (?1,?2)")?;
        for (i, line) in redact_text(text).lines().enumerate() {
            put.execute((i as i64 + 1, line))?;
        }
    }
    tx.commit()?;
    let mut stmt = db.prepare(sql)?;
    stmt.query_map([arg], |row| {
        Ok(json!({"line":row.get::<_,i64>(0)?, "text":row.get::<_,String>(1)?}))
    })?
    .take(MAX_LINES + 1)
    .collect()
}

pub(super) fn lookup(
    thread: &ThreadRecord,
    prompt: &str,
    enabled: bool,
    now: DateTime<Utc>,
) -> Result<Option<ChatMessage>, Response> {
    let Some(command) = prompt.strip_prefix("/receipt ") else {
        return Ok(None);
    };
    let invalid = || error(400, "invalid_receipt_query");
    let missing = || error(404, "receipt_unavailable");
    let (id, selector) = command.split_once(' ').ok_or_else(invalid)?;
    let selector = selector.trim();
    if validate_id(id).is_err()
        || selector.len() > MAX_QUERY_BYTES
        || selector.contains(['\n', '\r', '\0'])
    {
        return Err(invalid());
    }
    let (sql, arg) = if let Some(n) = selector.strip_prefix('#') {
        let line = n.parse::<std::num::NonZeroU32>().map_err(|_| invalid())?;
        (
            "SELECT rowid, body FROM lines WHERE rowid=?1",
            line.to_string(),
        )
    } else {
        (
            "SELECT rowid, body FROM lines WHERE lines MATCH ?1 ORDER BY rowid",
            crate::rag_sqlite::sanitize_fts_clause(selector).ok_or_else(invalid)?,
        )
    };
    let (history, _) = thread.verified_history().map_err(|_| missing())?;
    let m = history
        .iter()
        .find(|m| m.id == id)
        .filter(|m| enabled && allowed(thread, m) && fresh(m, now))
        .ok_or_else(missing)?;
    let hits = search(&m.content, sql, &arg).map_err(|_| error(503, "receipt_search_failed"))?;
    // This is model input. Keep metadata distinct from the SQL TRUNCATE
    // keyword so the policy checks the selected lines without a false alarm.
    let mut result =
        json!({"receipt":id, "untrusted_tool_data":[], "has_more": hits.len() > MAX_LINES});
    for hit in hits.into_iter().take(MAX_LINES) {
        let lines = result["untrusted_tool_data"].as_array_mut().unwrap();
        lines.push(hit);
        if result.to_string().len() > MAX_RESULT_BYTES {
            result["untrusted_tool_data"].as_array_mut().unwrap().pop();
            if result["untrusted_tool_data"].as_array().unwrap().is_empty() {
                return Err(error(413, "receipt_line_too_large"));
            }
            result["has_more"] = json!(true);
            break;
        }
    }
    Ok(Some(ChatMessage {
        pinned: true,
        ..ChatMessage::assistant(result.to_string())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_with_expired_deadline_fails_interrupted() {
        let expired = std::time::Instant::now() - std::time::Duration::from_millis(1);
        let err = search_with_deadline(
            "hello world",
            "SELECT rowid, body FROM lines WHERE lines MATCH ?1 ORDER BY rowid",
            "\"hello\"",
            expired,
        )
        .expect_err("expired deadline must abort receipt search");
        assert!(matches!(
            err,
            rusqlite::Error::SqliteFailure(inner, _)
                if inner.code == rusqlite::ErrorCode::OperationInterrupted
        ));
    }
}

//! Ordered lifecycle event log and its read-only cursor.
//!
//! Each event is written in the same transaction as the state change it
//! describes, so the log never reports a transition that did not commit.
//! Payloads hold identifiers and error codes only, never prompt or reply text.
use super::*;
use rusqlite::Transaction;

/// Every kind the log accepts. Anything else is a programming error.
const KINDS: [&str; 8] = [
    "accepted",
    "running",
    "completed",
    "failed",
    "cancelled",
    "interrupted",
    "continuation_scheduled",
    "continuation_halted",
];
const DEFAULT_PAGE_EVENTS: usize = 100;
const MAX_PAGE_EVENTS: usize = 500;
const MAX_THREAD_ID_BYTES: usize = 128;

fn known(kind: &str) -> rusqlite::Result<()> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(rusqlite::Error::InvalidParameterName(kind.to_owned()))
    }
}

/// Append one event inside the caller's transaction.
pub(super) fn record(
    db: &Transaction<'_>,
    thread: Option<&str>,
    prompt: Option<&str>,
    kind: &str,
    payload: Option<&Value>,
) -> rusqlite::Result<()> {
    known(kind)?;
    db.execute(
        "INSERT INTO turn_events(thread_id, prompt_id, kind, payload_json, created_at)
         VALUES(?,?,?,?,?)",
        params![
            thread,
            prompt,
            kind,
            payload.map(Value::to_string),
            Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

/// Append one event for a journal turn, copying the turn's thread.
pub(super) fn record_turn(
    db: &Transaction<'_>,
    prompt_id: &str,
    kind: &str,
    payload: Option<&Value>,
) -> rusqlite::Result<()> {
    known(kind)?;
    db.execute(
        "INSERT INTO turn_events(thread_id, prompt_id, kind, payload_json, created_at)
         SELECT thread_id, prompt_id, ?2, ?3, ?4 FROM turns WHERE prompt_id=?1",
        params![
            prompt_id,
            kind,
            payload.map(Value::to_string),
            Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

/// One `interrupted` event per open turn of a stopped owner. Call before the
/// rows themselves are marked interrupted, inside the same transaction.
pub(super) fn record_interrupted_owner(
    db: &Transaction<'_>,
    owner: &str,
    now: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO turn_events(thread_id, prompt_id, kind, payload_json, created_at)
         SELECT thread_id, prompt_id, 'interrupted', CASE status WHEN 'accepted'
         THEN '{\"error\":\"pre_launch_abandoned\"}' ELSE '{\"error\":\"daemon_restarted\"}' END, ?2
         FROM turns WHERE status IN ('accepted','running') AND owner=?1 ORDER BY started_at, prompt_id",
        params![owner, now],
    )?;
    Ok(())
}

pub(super) const THREAD_PAGE: &str =
    "SELECT seq, thread_id, prompt_id, kind, payload_json, created_at FROM turn_events
     WHERE seq > ?1 AND thread_id = ?3 ORDER BY seq LIMIT ?2";
const ALL_PAGE: &str =
    "SELECT seq, thread_id, prompt_id, kind, payload_json, created_at FROM turn_events
     WHERE seq > ?1 ORDER BY seq LIMIT ?2";

/// Events with `seq > after_seq`, oldest first, at most `limit` of them.
pub(super) fn page(
    db: &Connection,
    after_seq: i64,
    limit: usize,
    thread: Option<&str>,
) -> rusqlite::Result<Value> {
    let limit = limit.clamp(1, MAX_PAGE_EVENTS);
    // One extra row tells the reader whether another page exists.
    let fetch = limit as i64 + 1;
    let mut statement = db.prepare(if thread.is_some() { THREAD_PAGE } else { ALL_PAGE })?;
    let rows = match thread {
        Some(id) => statement.query(params![after_seq, fetch, id])?,
        None => statement.query(params![after_seq, fetch])?,
    };
    let mut events = rows
        .mapped(|row| {
            let payload: Option<String> = row.get(4)?;
            Ok(json!({
                "seq": row.get::<_, i64>(0)?,
                "thread_id": row.get::<_, Option<String>>(1)?,
                "prompt_id": row.get::<_, Option<String>>(2)?,
                "kind": row.get::<_, String>(3)?,
                "payload": payload.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
                "created_at": row.get::<_, String>(5)?,
            }))
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = events.len() > limit;
    events.truncate(limit);
    let next = events
        .last()
        .and_then(|event| event["seq"].as_i64())
        .unwrap_or(after_seq);
    Ok(json!({"events": events, "next_after_seq": next, "has_more": has_more}))
}

struct Cursor<'a> {
    after_seq: i64,
    limit: usize,
    thread: Option<&'a str>,
}

fn parse_cursor(query: Option<&str>) -> Result<Cursor<'_>, &'static str> {
    let mut cursor = Cursor {
        after_seq: 0,
        limit: DEFAULT_PAGE_EVENTS,
        thread: None,
    };
    let mut seen = [false; 3];
    for pair in query.unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').ok_or("invalid_query")?;
        let slot = match name {
            "after_seq" => 0,
            "limit" => 1,
            "thread_id" => 2,
            _ => return Err("unknown_query_parameter"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("duplicate_query_parameter");
        }
        match slot {
            0 => {
                cursor.after_seq = value
                    .parse::<i64>()
                    .ok()
                    .filter(|seq| *seq >= 0)
                    .ok_or("invalid_after_seq")?;
            }
            1 => {
                cursor.limit = value
                    .parse::<usize>()
                    .ok()
                    .filter(|limit| (1..=MAX_PAGE_EVENTS).contains(limit))
                    .ok_or("invalid_limit")?;
            }
            _ => {
                let safe = !value.is_empty()
                    && value.len() <= MAX_THREAD_ID_BYTES
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'));
                if !safe {
                    return Err("invalid_thread_id");
                }
                cursor.thread = Some(value);
            }
        }
    }
    Ok(cursor)
}

/// Handle `GET` or `HEAD` `/v1/turns/events?after_seq=<n>&limit=<k>[&thread_id=<id>]`.
pub(crate) fn respond_turn_events(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    let cursor = match parse_cursor(query) {
        Ok(cursor) => cursor,
        Err(code) => return error(400, code),
    };
    let Some(mut payload) = config
        .and_then(|config| config.journal.as_ref())
        .and_then(|journal| journal.events(cursor.after_seq, cursor.limit, cursor.thread))
    else {
        return error(503, "journal_unavailable");
    };
    payload["ok"] = json!(true);
    payload["schema_version"] = json!(SCHEMA_VERSION);
    json_response(200, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_defaults_and_bounds() {
        let cursor = parse_cursor(None).unwrap();
        assert_eq!((cursor.after_seq, cursor.limit, cursor.thread), (0, DEFAULT_PAGE_EVENTS, None));
        let cursor = parse_cursor(Some("after_seq=7&limit=500&thread_id=mcp:launch:a.b-c_d")).unwrap();
        assert_eq!((cursor.after_seq, cursor.limit), (7, MAX_PAGE_EVENTS));
        assert_eq!(cursor.thread, Some("mcp:launch:a.b-c_d"));
        for (query, code) in [
            ("limit=0", "invalid_limit"),
            ("limit=501", "invalid_limit"),
            ("after_seq=-1", "invalid_after_seq"),
            ("after_seq=x", "invalid_after_seq"),
            ("thread_id=", "invalid_thread_id"),
            ("thread_id=a%20b", "invalid_thread_id"),
            ("limit=1&limit=2", "duplicate_query_parameter"),
            ("other=1", "unknown_query_parameter"),
            ("limit", "invalid_query"),
        ] {
            assert_eq!(parse_cursor(Some(query)).err(), Some(code), "{query}");
        }
    }

    #[test]
    fn unknown_kind_is_refused() {
        let dir = crate::storage::tests::temp_root("turn-event-kind");
        let mut db = connect(&dir).unwrap();
        let tx = db.transaction().unwrap();
        assert!(record(&tx, None, None, "made_up", None).is_err());
        assert!(record(&tx, Some("t"), Some("p"), "accepted", None).is_ok());
    }

    #[test]
    fn route_requires_a_journal() {
        assert_eq!(respond_turn_events(Some("limit=0"), None).status, 400);
        assert_eq!(respond_turn_events(None, None).status, 503);
    }
}

//! Authenticated T3 reads. Keep the projection's original sort keys in cursors:
//! converting RFC3339 to milliseconds loses precision and changes SQLite ordering.
use super::*;
use crate::{dynamic_rag::truncate_utf8_bytes, http::decode_query_component};
use rusqlite::OptionalExtension;

const DEFAULT_MESSAGE_ROWS: usize = 10;
const DEFAULT_TRACE_ROWS: usize = 30;
const TRACE_SUMMARY_CHARS: i64 = 240;
// A default page shows whole replies. Longer ones expand by message ID.
pub(crate) const MESSAGE_CHARS: usize = 32 * 1024;
const DEFAULT_HISTORY_BYTES: usize = 256 * 1024;
// Completed children stay listed for the Subthreads tray. The cap keeps one parent's list
// bounded (about 100 x 0.5 KiB); `subagents_total` reports how many exist past it.
const SUBAGENT_ROWS: usize = 100;
const SUBAGENT_FIELD_CHARS: i64 = 64;
const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const MAX_HISTORY_ID_BYTES: usize = 1024;
// Hex doubles the JSON bytes. Literal history IDs need no JSON escaping.
// Reserve space for the timestamp, quotes and tuple delimiters.
const HEX_CHARS_PER_BYTE: usize = 2;
const CURSOR_METADATA_BYTES: usize = 128;
const MAX_CURSOR_BYTES: usize = HEX_CHARS_PER_BYTE * (MAX_HISTORY_ID_BYTES + CURSOR_METADATA_BYTES);
const MAX_PAGE_ROWS: usize = 100;
const DEFAULT_OUTPUT_ROWS: usize = 50;
// Bound the image list one message can carry in a page.
const MAX_MESSAGE_ATTACHMENTS: usize = 16;
const MAX_ATTACHMENT_ID_BYTES: usize = 256;
const ATTACHMENT_MIME_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// T3 attachment IDs are file stems. Allow no dot, separator or drive prefix.
pub(crate) fn attachment_id(id: &str) -> bool {
    id.len() <= MAX_ATTACHMENT_ID_BYTES
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

/// Authenticated daemon path for one validated attachment ID.
pub(crate) fn attachment_path(id: &str) -> String {
    fw_contract::T3_ATTACHMENT.replace("{id}", id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target<'a> {
    Threads,
    Thread(&'a str),
    Outputs,
}

#[derive(Default)]
pub(super) struct Page {
    limit: Option<usize>,
    max_chars: Option<usize>,
    max_bytes: Option<usize>,
    cursor: Option<Cursor>,
    before_id: Option<String>,
    before_seq: Option<i64>,
    before_trace_id: Option<String>,
}

pub(super) enum Request {
    Threads(u32),
    Outputs(Page),
    Thread(String, Page),
    Message(String, String),
}

// Imported items can contain nested, percent-escaped provider IDs longer than
// thread IDs. Treat these as literal SQLite keys only, never as CLI arguments.
fn history_id(value: &str) -> bool {
    value.len() <= MAX_HISTORY_ID_BYTES
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !value.contains("..")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":_-.%".contains(&c))
        && value.split('%').skip(1).all(|s| {
            s.as_bytes()
                .get(..2)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Cursor {
    Key(Value, String),
    Reference { rowid: i64, digest: [u8; 32] },
}

// Keep ordinary cursors independent of the anchor row. For unusual or oversized
// keys, bind a compact SQLite reference to the exact tuple so rowid reuse expires it.
fn encode_cursor(db: &Connection, key: &(Value, String)) -> rusqlite::Result<String> {
    let bytes = json!(key).to_string();
    if history_id(&key.1) && bytes.len() <= MAX_CURSOR_BYTES / HEX_CHARS_PER_BYTE {
        return Ok(hex::encode(bytes));
    }
    let rowid: i64 = db.query_row(
        "SELECT rowid FROM orchestration_v2_projection_messages WHERE message_id=?1",
        [&key.1],
        |r| r.get(0),
    )?;
    let digest = blake3::hash(bytes.as_bytes());
    Ok(hex::encode(
        json!({"rowid":rowid,"digest":digest.as_bytes()}).to_string(),
    ))
}

fn decode_cursor(raw: &str) -> Option<Cursor> {
    if raw.len() > MAX_CURSOR_BYTES {
        return None;
    }
    let cursor = serde_json::from_slice(&hex::decode(raw).ok()?).ok()?;
    if let Cursor::Key(stamp, id) = &cursor
        && (!history_id(id) || millis(stamp).is_none())
    {
        return None;
    }
    Some(cursor)
}

fn millis(stamp: &Value) -> Option<i64> {
    if let Some(n) = stamp.as_i64() {
        return Some(n);
    }
    let stamp = stamp.as_str()?;
    chrono::DateTime::parse_from_rfc3339(stamp)
        .ok()
        .map(|dt| dt.timestamp_millis())
        .or_else(|| stamp.parse().ok())
}

impl Page {
    fn parse(query: &str, outputs: bool) -> Result<Self, &'static str> {
        let mut page = Self::default();
        for pair in query.split_terminator('&') {
            let (name, raw) = pair.split_once('=').ok_or("invalid_query")?;
            let value = decode_query_component(raw)?;
            let number = || !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit());
            match name {
                "limit" if page.limit.is_none() && number() => {
                    let n = value.parse().map_err(|_| "invalid_limit")?;
                    if !(1..=MAX_PAGE_ROWS).contains(&n) {
                        return Err("invalid_limit");
                    }
                    page.limit = Some(n);
                }
                "max_chars" if !outputs && page.max_chars.is_none() && number() => {
                    page.max_chars = Some(value.parse::<usize>().ok()
                        .filter(|n| (1..=MAX_MESSAGE_BYTES).contains(n)).ok_or("invalid_max_chars")?);
                }
                "max_bytes" if !outputs && page.max_bytes.is_none() && number() => {
                    page.max_bytes = Some(value.parse::<usize>().ok()
                        .filter(|n| (1..=MAX_MESSAGE_BYTES).contains(n)).ok_or("invalid_max_bytes")?);
                }
                "cursor" if outputs && page.cursor.is_none() => {
                    page.cursor = Some(decode_cursor(&value).ok_or("invalid_cursor")?);
                }
                "before_id" if !outputs && page.before_id.is_none() && history_id(&value) => {
                    page.before_id = Some(value);
                }
                "before_seq" if !outputs && page.before_seq.is_none() && number() => {
                    page.before_seq = Some(value.parse().map_err(|_| "invalid_query")?);
                }
                "before_trace_id"
                    if !outputs && page.before_trace_id.is_none() && history_id(&value) =>
                {
                    page.before_trace_id = Some(value);
                }
                _ => return Err("invalid_query"),
            }
        }
        if query.ends_with('&') || (page.before_trace_id.is_some() && page.before_seq.is_none()) {
            return Err("invalid_query");
        }
        Ok(page)
    }
}

impl Request {
    pub(super) fn parse(target: Target<'_>, head: &Head<'_>) -> Result<Self, &'static str> {
        let query = head.query.unwrap_or_default();
        if head.method == "POST" && !query.is_empty() {
            return Err("invalid_query");
        }
        match target {
            Target::Threads if query.is_empty() => Ok(Self::Threads(0)),
            Target::Threads => query
                .strip_prefix("offset=")
                .and_then(|v| v.parse().ok())
                .map(Self::Threads)
                .ok_or("invalid_query"),
            Target::Outputs => Ok(Self::Outputs(Page::parse(query, true)?)),
            Target::Thread(rest) => {
                let (raw, message) = match rest.split_once("/messages/") {
                    Some((id, msg)) if head.method != "POST" => (id, Some(msg)),
                    _ => (rest, None),
                };
                let id = decode_query_component(raw)?;
                if !valid(&id) {
                    return Err("invalid_id");
                }
                if let Some(raw) = message {
                    let mid = decode_query_component(raw)?;
                    if !query.is_empty() || !history_id(&mid) {
                        return Err("invalid_request");
                    }
                    return Ok(Self::Message(id, mid));
                }
                Ok(Self::Thread(id, Page::parse(query, false)?))
            }
        }
    }

    pub(super) fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Thread(id, _) | Self::Message(id, _) => Some(id),
            _ => None,
        }
    }

    pub(super) fn read(&self, db: &Connection) -> rusqlite::Result<Response> {
        let data = match self {
            Self::Threads(offset) => list(db, *offset)?,
            Self::Outputs(page) => {
                let after = match &page.cursor {
                    None => None,
                    Some(Cursor::Key(at, id)) => Some((at.clone(), id.clone())),
                    Some(Cursor::Reference { rowid, digest }) => {
                        let key = db.query_row(
                            "SELECT created_at,message_id FROM orchestration_v2_projection_messages WHERE rowid=?1",
                            [rowid], |r| Ok((stamp(r, 0)?, r.get::<_, String>(1)?))).optional()?;
                        let Some(key) = key.filter(|key| {
                            blake3::hash(json!(key).to_string().as_bytes()).as_bytes() == digest
                        }) else {
                            return Ok(error(409, "cursor_expired"));
                        };
                        Some(key)
                    }
                };
                outputs(db, page, after)?
            }
            Self::Thread(id, page) => {
                if let Some(mid) = &page.before_id
                    && !db
                        .prepare(
                            "SELECT 1 FROM orchestration_v2_projection_messages
                        WHERE thread_id=?1 AND message_id=?2",
                        )?
                        .exists(params![id, mid])?
                {
                    return Ok(error(409, "cursor_expired"));
                }
                detail(db, id, page)?
            }
            Self::Message(id, mid) => {
                let Some(value) = db
                    .query_row(
                        &format!("{MESSAGE_SELECT} WHERE thread_id=?1 AND message_id=?2"),
                        params![id, mid],
                        |row| message(row, None),
                    )
                    .optional()?
                else {
                    return Ok(error(404, "t3_message_not_found"));
                };
                value
            }
        };
        Ok(json_response(200, &data))
    }
}

fn trim_content(clean: &mut String, limit: Option<usize>) -> bool {
    let bytes = match limit {
        Some(n) if n >= clean.len() => return false,
        Some(n) => clean
            .char_indices()
            .nth(n)
            .map_or(clean.len(), |(idx, _)| idx),
        None => truncate_utf8_bytes(clean, MAX_MESSAGE_BYTES).len(),
    };
    let truncated = bytes < clean.len();
    clean.truncate(bytes);
    truncated
}

fn bounded(text: &str, limit: Option<usize>) -> (String, usize, bool) {
    bound_redacted(redact_secrets_only(text), limit)
}

fn bound_redacted(mut clean: String, limit: Option<usize>) -> (String, usize, bool) {
    let total = clean.chars().count();
    let truncated = trim_content(&mut clean, limit);
    (clean, total, truncated)
}

const MESSAGE_SELECT: &str =
    "SELECT thread_id,message_id,role,created_at,coalesce(json_extract(payload_json,'$.text'),''),
    coalesce(json_extract(payload_json,'$.streaming'),0)=1,
    CASE WHEN json_type(payload_json,'$.attachments')='array'
      THEN json_extract(payload_json,'$.attachments') END
    FROM orchestration_v2_projection_messages";

fn stamp(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Value> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Integer(n) => Ok(json!(n)),
        _ => Ok(json!(row.get::<_, String>(idx)?)),
    }
}

fn message(row: &rusqlite::Row<'_>, limit: Option<usize>) -> rusqlite::Result<Value> {
    let clean = redact_secrets_only(&row.get::<_, String>(4)?);
    // Page and expansion must agree even when their UTF-8 cutoffs differ.
    let revision = blake3::hash(clean.as_bytes()).to_hex().to_string();
    let (content, total, truncated) = bound_redacted(clean, limit);
    Ok(
        json!({"thread_id":row.get::<_,String>(0)?,"message_id":row.get::<_,String>(1)?,
        "role":row.get::<_,String>(2)?,"created_at":stamp(row,3)?,
        "content":content,"content_revision":revision,"total_chars":total,"truncated":truncated,
        "streaming":row.get::<_,bool>(5)?,
        "attachments":image_attachments(row.get::<_,Option<String>>(6)?.as_deref())}),
    )
}

// T3 stores message images as `<attachments dir>/<id>.<ext>`. Expose only image
// metadata and the daemon route, never the host path or non-image attachments.
fn image_attachments(raw: Option<&str>) -> Vec<Value> {
    let Some(items) = raw.and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item["type"] == "image")
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| attachment_id(id))?;
            let mime = item["mimeType"].as_str().filter(|m| ATTACHMENT_MIME_TYPES.contains(m));
            let name = item["name"].as_str().map(|n| redacted_preview(n, MAX_TITLE_CHARS));
            Some(json!({"id":id,"type":"image","name":name,"mime_type":mime,
                "size_bytes":item["sizeBytes"].as_u64(),"url":attachment_path(id)}))
        })
        .take(MAX_MESSAGE_ATTACHMENTS)
        .collect()
}

// Sort only keys from the covering (thread_id,created_at,message_id) index.
// Fetch JSON for a bounded batch afterwards, skipping user/blank rows until
// we have one more output than requested, or exhaust the active threads.
const OUTPUT_SCAN_ROWS: usize = MAX_PAGE_ROWS * 2;
pub(super) fn outputs(
    db: &Connection,
    page: &Page,
    mut after: Option<(Value, String)>,
) -> rusqlite::Result<Value> {
    let limit = page.limit.unwrap_or(DEFAULT_OUTPUT_ROWS);
    let sql = format!(
        "WITH active AS (SELECT t.thread_id,t.title {ACTIVE}),
        batch AS MATERIALIZED (
          SELECT m.created_at,m.message_id,m.thread_id FROM active a
          CROSS JOIN orchestration_v2_projection_messages m ON m.thread_id=a.thread_id
          WHERE ?1 IS NULL OR (m.created_at,m.message_id)<(?1,?2)
          ORDER BY m.created_at DESC,m.message_id DESC LIMIT ?3)
        SELECT b.created_at,b.message_id,b.thread_id,coalesce(substr(a.title,1,?4),''),
          CASE WHEN m.role='assistant' THEN json_extract(m.payload_json,'$.text') END
        FROM batch b JOIN active a ON a.thread_id=b.thread_id
        JOIN orchestration_v2_projection_messages m ON m.message_id=b.message_id
        ORDER BY b.created_at DESC,b.message_id DESC"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut result = Vec::new();
    let mut cursor = None;
    loop {
        let at = after.as_ref().map(|(v, _)| match v.as_i64() {
            Some(n) => rusqlite::types::Value::Integer(n),
            None => rusqlite::types::Value::Text(v.as_str().unwrap_or_default().to_owned()),
        });
        let mut batch = stmt.query(params![
            at,
            after.as_ref().map(|(_, id)| id),
            OUTPUT_SCAN_ROWS as i64,
            MAX_TITLE_CHARS + REDACTION_LOOKAHEAD
        ])?;
        let mut scanned = 0;
        while let Some(row) = batch.next()? {
            scanned += 1;
            let key = (stamp(row, 0)?, row.get::<_, String>(1)?);
            after = Some(key.clone());
            let Some(text) = row.get::<_, Option<String>>(4)? else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            if result.len() == limit {
                return Ok(json!({"outputs":result,"next_cursor":cursor}));
            }
            let (preview, total, truncated) = bounded(&text, Some(OUTPUT_PREVIEW_CHARS as usize));
            let created = millis(&key.0).ok_or(rusqlite::Error::InvalidQuery)?;
            result.push(
                json!({"message_id":key.1,"thread_id":row.get::<_,String>(2)?,
                "thread_title":redacted_preview(&row.get::<_,String>(3)?, MAX_TITLE_CHARS),"created_at_ms":created,
                "preview":preview,"total_chars":total,"truncated":truncated}),
            );
            if result.len() == limit {
                cursor = Some(encode_cursor(db, &key)?);
            }
        }
        if scanned < OUTPUT_SCAN_ROWS {
            return Ok(json!({"outputs":result,"next_cursor":null}));
        }
    }
}

/// Scan once in display order, retaining the same redacted rows as /messages/{id}.
/// Charge the exact serialized size, including JSON escaping and array separators.
pub(crate) fn saved_detail(
    db: &Connection,
    id: &str,
    max_bytes: usize,
) -> rusqlite::Result<Option<Value>> {
    let mut data = detail_metadata(db, id, &Page::default())?;
    let mut bytes = data.to_string().len();
    if bytes > max_bytes {
        return Ok(None);
    }
    let mut statement = db.prepare(&format!(
        "{MESSAGE_SELECT} WHERE thread_id=?1 ORDER BY created_at,message_id"
    ))?;
    let mut rows = statement.query([id])?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next()? {
        let item = message(row, None)?;
        bytes = bytes
            .saturating_add(usize::from(!messages.is_empty()))
            .saturating_add(item.to_string().len());
        if bytes > max_bytes {
            return Ok(None);
        }
        messages.push(item);
    }
    data["messages"] = Value::Array(messages);
    Ok(Some(data))
}

// Snapshots are already redacted. Preserve total_chars and any prior truncation,
// including a preview-only reply written by an older daemon.
fn project_saved(row: &mut Value, limit: Option<usize>) {
    if let Some(Value::String(content)) = row.get_mut("content")
        && trim_content(content, limit)
    {
        row["truncated"] = json!(true);
    }
}

/// Only unanchored message pages describe the current tail. Reuse the same
/// validation and byte budget for browser polls and explicit limits.
pub(crate) struct RecentPage(Page);

impl RecentPage {
    pub(crate) fn parse(query: &str) -> Option<Self> {
        let page = Page::parse(query, false).ok()?;
        (page.before_id.is_none() && page.before_seq.is_none()).then_some(Self(page))
    }

    #[cfg(test)]
    pub(crate) fn read(&self, db: &Connection, id: &str) -> Value {
        detail(db, id, &self.0).unwrap()
    }
}

/// Compare the same projection as detail(), including the exclusive cursor.
/// A matching suffix alone cannot distinguish 11 messages from the last 10.
pub(crate) fn saved_tail_matches(data: &Value, poll: &Value, page: &RecentPage) -> bool {
    let (Some(rows), Some(latest)) = (data["messages"].as_array(), poll["messages"].as_array())
    else {
        return false;
    };
    let Some(start) = rows.len().checked_sub(latest.len()) else {
        return false;
    };
    let more = start > 0;
    if poll.get("has_more").is_some_and(|v| v.as_bool() != Some(more)) {
        return false;
    }
    if more {
        if latest.is_empty()
            || !poll["next_before_id"].is_string()
            || poll["next_before_id"] != latest[0]["message_id"]
        {
            return false;
        }
    } else if !poll["next_before_id"].is_null() {
        return false;
    }
    // Upgrade preview-only snapshots. A byte-capped UTF-8 row can be short
    // by up to three bytes.
    if rows.iter().any(|row| {
        row["truncated"] == true
            && row["content"]
                .as_str()
                .is_some_and(|s| s.len() < MAX_MESSAGE_BYTES - 3)
    }) {
        return false;
    }
    let mut remaining = page.0.byte_budget();
    for (i, (saved, live)) in rows[start..].iter().zip(latest).rev().enumerate() {
        let mut projected = saved.clone();
        project_saved(&mut projected, Some(page.0.max_chars.unwrap_or(MESSAGE_CHARS)));
        if !fits_page(&mut projected, &mut remaining, i == 0) || &projected != live {
            return false;
        }
    }
    true
}

/// Check the oldest row and one moving window before the visible tail.
/// Seek by the saved boundary, never OFFSET. Compare full saved projections
/// (including content_revision), independent of unrelated DB or trace writes.
/// None means stale. Zero restarts the sweep on the next poll.
pub(crate) fn check_saved_prefix(
    db: &Connection,
    id: &str,
    rows: &[Value],
    end: usize,
) -> rusqlite::Result<Option<usize>> {
    let Some(anchor) = rows.get(end).and_then(|row| row["message_id"].as_str()) else {
        return Ok(None);
    };
    if end > DEFAULT_MESSAGE_ROWS {
        let sql = format!("{MESSAGE_SELECT} WHERE thread_id=?1 ORDER BY created_at,message_id LIMIT 1");
        let first = db.query_row(&sql, [id], |row| message(row, None)).optional()?;
        if first.as_ref() != rows.first() {
            return Ok(None);
        }
    }
    let mut stmt = db.prepare(&format!(
        "{MESSAGE_SELECT} WHERE thread_id=?1 AND (created_at,message_id) < (
            SELECT created_at,message_id FROM orchestration_v2_projection_messages
            WHERE thread_id=?1 AND message_id=?2)
         ORDER BY created_at DESC,message_id DESC LIMIT ?3"
    ))?;
    let mut live = stmt.query(params![id, anchor, DEFAULT_MESSAGE_ROWS as i64 + 1])?;
    let start = end.saturating_sub(DEFAULT_MESSAGE_ROWS);
    for expected in rows[start..end].iter().rev() {
        let Some(row) = live.next()? else {
            return Ok(None);
        };
        if &message(row, None)? != expected {
            return Ok(None);
        }
    }
    if start == 0 && live.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(start))
}

/// Read an owned snapshot after applying local overlays. A live message-level 404
/// is authoritative, even if the saved thread still contains that message.
pub(crate) fn saved_response(
    head: &Head<'_>,
    target: Target<'_>,
    fallback: &Response,
    mut data: Value,
) -> Option<Response> {
    if head.method != "GET" || !matches!(fallback.status, 404 | 503) {
        return None;
    }
    if fallback.status == 404
        && serde_json::from_slice::<Value>(&fallback.body).ok()?["error"]["code"]
            != "t3_thread_not_found"
    {
        return None;
    }
    let request = Request::parse(target, head).ok()?;
    let id = request.thread_id()?;
    if data["id"] != id {
        return None;
    }
    let page = match request {
        Request::Message(_, mid) => {
            let rows = data.get_mut("messages")?.as_array_mut()?;
            let Some(row) = rows.iter_mut().find(|row| row["message_id"] == mid) else {
                return Some(error(404, "t3_message_not_found"));
            };
            project_saved(row, None);
            return Some(json_response(200, row));
        }
        Request::Thread(_, page) if page.before_seq.is_none() => page,
        _ => return None,
    };
    let rows = data.get_mut("messages")?.as_array_mut()?;
    let chars = page.max_chars.unwrap_or(MESSAGE_CHARS);
    // The detached browser poll displays the entire saved transcript.
    // Explicit pages use the live row, byte and exclusive anchor rules.
    if page.limit.is_none() && page.before_id.is_none() && page.max_bytes.is_none() {
        for row in rows {
            project_saved(row, Some(chars));
        }
        data["next_before_id"] = Value::Null;
    } else {
        if let Some(anchor) = &page.before_id {
            let Some(end) = rows.iter().position(|row| row["message_id"] == *anchor) else {
                return Some(error(409, "cursor_expired"));
            };
            rows.truncate(end);
        }
        let mut remaining = page.byte_budget();
        let end = rows.len();
        let mut start = end;
        let limit = page.limit.unwrap_or(DEFAULT_MESSAGE_ROWS);
        for row in rows.iter_mut().rev().take(limit) {
            project_saved(row, Some(chars));
            if !fits_page(row, &mut remaining, start == end) {
                break;
            }
            start -= 1;
        }
        rows.drain(..start);
        let next = (start > 0).then(|| rows[0]["message_id"].clone());
        data["next_before_id"] = next.unwrap_or(Value::Null);
        if page.before_id.is_some() {
            data["traces"] = json!([]);
        } else if let Some(limit) = page.limit
            && let Some(traces) = data["traces"].as_array_mut()
        {
            traces.drain(..traces.len().saturating_sub(limit));
        }
    }
    // Only the newest trace batch is persisted.
    data["next_before_seq"] = Value::Null;
    data["next_before_trace_id"] = Value::Null;
    data["detached"] = json!(true);
    Some(json_response(200, &data))
}

impl Page {
    fn byte_budget(&self) -> usize {
        self.max_bytes.unwrap_or(if self.max_chars.is_some() {
            MAX_MESSAGE_BYTES
        } else {
            DEFAULT_HISTORY_BYTES
        })
    }
}

// Never split a later row across pages. Only the newest row can be clipped.
fn fits_page(item: &mut Value, remaining: &mut usize, first: bool) -> bool {
    let content = item["content"].as_str().unwrap_or_default();
    if *remaining == 0 || (!first && content.len() > *remaining) {
        return false;
    }
    if content.len() > *remaining {
        item["content"] = json!(truncate_utf8_bytes(content, *remaining));
        item["truncated"] = json!(true);
        *remaining = 0;
    } else {
        *remaining -= content.len();
    }
    true
}

// before_id anchors the message tuple. before_seq anchors the trace ordinal,
// with before_trace_id disambiguating equal ordinals. Advance either or both.
pub(super) fn detail(db: &Connection, id: &str, page: &Page) -> rusqlite::Result<Value> {
    let limit = page.limit.unwrap_or(DEFAULT_MESSAGE_ROWS);
    let mut messages = Vec::new();
    let mut more = false;
    // Budget the redacted UTF-8 content across messages, newest first.
    let mut remaining = page.byte_budget();
    if page.before_id.is_some() || page.before_seq.is_none() {
        let sql = format!(
            "{MESSAGE_SELECT} WHERE thread_id=?1 AND
            (?2 IS NULL OR (created_at,message_id)<(SELECT created_at,message_id
            FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND message_id=?2))
            ORDER BY created_at DESC,message_id DESC LIMIT ?3"
        );
        let mut statement = db.prepare(&sql)?;
        let mut rows = statement.query(params![id, page.before_id, limit as i64 + 1])?;
        while let Some(row) = rows.next()? {
            if messages.len() == limit || remaining == 0 {
                more = true;
                break;
            }
            let mut item = message(row, Some(page.max_chars.unwrap_or(MESSAGE_CHARS)))?;
            if !fits_page(&mut item, &mut remaining, messages.is_empty()) {
                more = true;
                break;
            }
            messages.push(item);
        }
    }
    messages.reverse();
    let mut data = detail_metadata(db, id, page)?;
    if more {
        data["next_before_id"] = messages[0]["message_id"].clone();
    }
    data["messages"] = Value::Array(messages);
    Ok(data)
}

fn detail_metadata(db: &Connection, id: &str, page: &Page) -> rusqlite::Result<Value> {
    let mut agents = rows(
        db,
        "SELECT json_object('id',subagent_id,'title',substr(json_extract(payload_json,'$.title'),1,?3),\
         'status',status,'child_thread_id',child_thread_id,\
         'model',substr(json_extract(payload_json,'$.model'),1,?4),\
         'started_at',substr(json_extract(payload_json,'$.startedAt'),1,?4),\
         'updated_at',updated_at,'completed_at',completed_at) \
         FROM orchestration_v2_projection_subagents \
         WHERE thread_id=?1 ORDER BY completed_at IS NULL DESC,updated_at DESC LIMIT ?2",
        params![id, SUBAGENT_ROWS as i64, MAX_TITLE_CHARS + REDACTION_LOOKAHEAD, SUBAGENT_FIELD_CHARS],
    )?;
    for agent in &mut agents {
        redact_field(&mut agent["title"], MAX_TITLE_CHARS);
    }
    // Count only when the page is full: a short page is already the whole list.
    let subagents_total: i64 = if agents.len() < SUBAGENT_ROWS {
        agents.len() as i64
    } else {
        db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_subagents WHERE thread_id=?1",
            [id],
            |r| r.get(0),
        )?
    };
    let subagents_truncated = subagents_total > agents.len() as i64;
    let trace_sql = "SELECT json_object('id',turn_item_id,'seq',ordinal,'type',type,'status',status,\
        'updated_at',updated_at,'summary',substr(\
        CASE type \
        WHEN 'command_execution' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.input')='text' \
            THEN json_extract(payload_json,'$.input') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        WHEN 'dynamic_tool' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.toolName')='text' \
            THEN json_extract(payload_json,'$.toolName') END,char(9,10,13,32)),''),type) \
        WHEN 'file_change' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.fileName')='text' \
            THEN json_extract(payload_json,'$.fileName') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        ELSE coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.summary')='text' \
            THEN json_extract(payload_json,'$.summary') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.text')='text' \
            THEN json_extract(payload_json,'$.text') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        END,1,?2)) \
        FROM orchestration_v2_projection_turn_items \
        WHERE thread_id=?1 AND type IN \
          ('reasoning','command_execution','dynamic_tool','file_change','file_search','web_search') \
        AND (?4 IS NULL OR (ordinal,turn_item_id)<(?4,coalesce(?5,''))) \
        ORDER BY ordinal DESC,turn_item_id DESC LIMIT ?3";
    let limit = page.limit.unwrap_or(DEFAULT_TRACE_ROWS);
    let mut traces = Vec::new();
    if (page.before_seq.is_some() || page.before_id.is_none())
        && db.table_exists(None, "orchestration_v2_projection_turn_items")?
    {
        traces = rows(
            db,
            trace_sql,
            params![
                id,
                TRACE_SUMMARY_CHARS + REDACTION_LOOKAHEAD,
                limit as i64 + 1,
                page.before_seq,
                page.before_trace_id
            ],
        )?;
    }
    let more = traces.len() > limit;
    traces.truncate(limit);
    traces.reverse();
    for trace in &mut traces {
        redact_field(&mut trace["summary"], TRACE_SUMMARY_CHARS);
    }
    Ok(
        json!({"source":"t3","id":id,"messages":[],"subagents":agents,
        "subagents_total":subagents_total,"subagents_truncated":subagents_truncated,"traces":traces,
        "next_before_id":null,"next_before_seq":more.then(||&traces[0]["seq"]),
        "next_before_trace_id":more.then(||&traces[0]["id"])}),
    )
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;

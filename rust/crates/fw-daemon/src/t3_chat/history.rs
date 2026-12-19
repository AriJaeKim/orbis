//! Authenticated T3 reads. Keep the projection's original sort keys in cursors:
//! converting RFC3339 to milliseconds loses precision and changes SQLite ordering.
use super::*;
use crate::{dynamic_rag::truncate_utf8_bytes, http::decode_query_component};
use rusqlite::OptionalExtension;

const DEFAULT_MESSAGE_ROWS: usize = 10;
const DEFAULT_TRACE_ROWS: usize = 30;
const TRACE_SUMMARY_CHARS: i64 = 240;
// A default page shows whole replies. Longer ones expand by message ID.
const MESSAGE_CHARS: usize = 32 * 1024;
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
// Match the web thread media renderer's att-<stem>.<raster> grammar.
const MAX_UPLOAD_STEM_BYTES: usize = 85;
const ATTACHMENT_MIME_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// T3 attachment IDs are file stems. Allow no dot, separator or drive prefix.
pub(crate) fn attachment_id(id: &str) -> bool {
    id.len() <= MAX_ATTACHMENT_ID_BYTES
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

/// Authenticated daemon path for one validated attachment ID.
pub(crate) fn attachment_path(id: &str) -> String {
    fw_contract::T3_ATTACHMENT.replace("{id}", id)
}

fn image_target_id(target: &str) -> Option<&str> {
    let prefix = fw_contract::T3_ATTACHMENT.strip_suffix("{id}")?;
    target.strip_prefix(prefix).filter(|id| attachment_id(id))
}

// Only canonical daemon routes cross the wire. The shared Markdown parser
// validates managed raster paths and excludes fenced examples. Check names
// again after decoding so a percent-encoded credential cannot be promoted.
fn image_routes(text: &str) -> impl Iterator<Item = String> + '_ {
    use fw_core::secrets::looks_like_raw_secret;
    crate::web_host_routes::managed_image_targets(text, |s| image_target_id(s).is_some())
        .filter_map(|target| {
            if let Some(id) = image_target_id(target) {
                return (!looks_like_raw_secret(id, true)).then(|| attachment_path(id));
            }
            let route = fw_contract::ROUTE_MEDIA_LOCAL;
            let decoded;
            let path = if let Some(query) = target.strip_prefix(route) {
                decoded =
                    crate::workspace_routes::percent_decode(query.strip_prefix("?path=")?).ok()?;
                decoded.as_str()
            } else {
                target
            };
            let name = path.rsplit_once('/')?.1;
            let prefix = crate::web_host_routes::UPLOAD_ID_PREFIX;
            if !path.starts_with("media/") {
                let stem = name.strip_prefix(prefix)?.rsplit_once('.')?.0;
                if stem.is_empty() || stem.len() > MAX_UPLOAD_STEM_BYTES || stem.contains('.') {
                    return None;
                }
            }
            if name.len() > MAX_ATTACHMENT_ID_BYTES
                || looks_like_raw_secret(name.strip_prefix(prefix).unwrap_or(name), true)
            {
                return None;
            }
            Some(format!("{route}?path={}", path.replace('/', "%2F")))
        })
}

pub(super) fn add_image_refs(item: &mut Value, clean: &str, preview: &str) {
    if clean.len() <= preview.len() || !clean.contains("](") {
        return;
    }
    let visible: Vec<_> = image_routes(preview).collect();
    let mut refs = Vec::new();
    for route in image_routes(clean) {
        if visible.contains(&route)
            || refs.contains(&route)
            || item["attachments"].as_array().is_some_and(|images| {
                images
                    .iter()
                    .any(|image| image["url"].as_str() == Some(route.as_str()))
            })
        {
            continue;
        }
        refs.push(route);
        if refs.len() == MAX_MESSAGE_ATTACHMENTS {
            break;
        }
    }
    if !refs.is_empty() {
        item["image_refs"] = json!(refs);
    }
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
                    page.max_chars = Some(
                        value
                            .parse::<usize>()
                            .ok()
                            .filter(|n| (1..=MAX_MESSAGE_BYTES).contains(n))
                            .ok_or("invalid_max_chars")?,
                    );
                }
                "max_bytes" if !outputs && page.max_bytes.is_none() && number() => {
                    page.max_bytes = Some(
                        value
                            .parse::<usize>()
                            .ok()
                            .filter(|n| (1..=MAX_MESSAGE_BYTES).contains(n))
                            .ok_or("invalid_max_bytes")?,
                    );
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
                        |row| message(row, None, MAX_MESSAGE_BYTES).map(|(item, _)| item),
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

fn bound_redacted(clean: &str, limit: Option<usize>) -> (&str, usize) {
    let total = clean.chars().count();
    let bytes = match limit {
        Some(n) => clean
            .char_indices()
            .nth(n)
            .map_or(clean.len(), |(idx, _)| idx),
        None => clean.len(),
    };
    (&clean[..bytes], total)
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

fn message(
    row: &rusqlite::Row<'_>,
    limit: Option<usize>,
    max_bytes: usize,
) -> rusqlite::Result<(Value, usize)> {
    let clean = redact_secrets_only(&row.get::<_, String>(4)?);
    // Page and expansion must agree even when their UTF-8 cutoffs differ.
    let revision = blake3::hash(clean.as_bytes()).to_hex().to_string();
    let (prefix, total) = bound_redacted(&clean, limit);
    let content = truncate_utf8_bytes(prefix, max_bytes);
    let truncated = content.len() < clean.len();
    let mut item = json!({"thread_id":row.get::<_,String>(0)?,"message_id":row.get::<_,String>(1)?,
        "role":row.get::<_,String>(2)?,"created_at":stamp(row,3)?,
        "content":content,"content_revision":revision,"total_chars":total,"truncated":truncated,
        "streaming":row.get::<_,bool>(5)?,
        "attachments":image_attachments(row.get::<_,Option<String>>(6)?.as_deref())});
    add_image_refs(&mut item, &clean, content);
    // A split code point still exhausts the page budget.
    Ok((item, prefix.len().min(max_bytes)))
}

// T3 stores message images as `<attachments dir>/<id>.<ext>`. Expose only image
// metadata and the daemon route, never the host path or non-image attachments.
pub(super) fn image_attachments(raw: Option<&str>) -> Vec<Value> {
    let Some(items) = raw.and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item["type"] == "image")
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| attachment_id(id))?;
            let mime = item["mimeType"]
                .as_str()
                .filter(|m| ATTACHMENT_MIME_TYPES.contains(m));
            let name = item["name"]
                .as_str()
                .map(|n| redacted_preview(n, MAX_TITLE_CHARS));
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
          CASE WHEN m.role='assistant' THEN coalesce(json_extract(m.payload_json,'$.text'),'') END,
          CASE WHEN m.role='assistant' AND json_type(m.payload_json,'$.attachments')='array'
            THEN json_extract(m.payload_json,'$.attachments') END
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
            let attachments = image_attachments(row.get::<_, Option<String>>(5)?.as_deref());
            if text.trim().is_empty() && attachments.is_empty() {
                continue;
            }
            if result.len() == limit {
                return Ok(json!({"outputs":result,"next_cursor":cursor}));
            }
            let clean = redact_secrets_only(&text);
            let (preview, total) = bound_redacted(&clean, Some(OUTPUT_PREVIEW_CHARS as usize));
            let truncated = preview.len() < clean.len();
            let created = millis(&key.0).ok_or(rusqlite::Error::InvalidQuery)?;
            let mut output = json!({"message_id":key.1,"thread_id":row.get::<_,String>(2)?,
                "thread_title":redacted_preview(&row.get::<_,String>(3)?, MAX_TITLE_CHARS),"created_at_ms":created,
                "preview":preview,"total_chars":total,"truncated":truncated});
            if !attachments.is_empty() {
                output["attachments"] = Value::Array(attachments);
            }
            add_image_refs(&mut output, &clean, preview);
            result.push(output);
            if result.len() == limit {
                cursor = Some(encode_cursor(db, &key)?);
            }
        }
        if scanned < OUTPUT_SCAN_ROWS {
            return Ok(json!({"outputs":result,"next_cursor":null}));
        }
    }
}

// before_id anchors the message tuple. before_seq anchors the trace ordinal,
// with before_trace_id disambiguating equal ordinals. Advance either or both.
pub(super) fn detail(db: &Connection, id: &str, page: &Page) -> rusqlite::Result<Value> {
    let limit = page.limit.unwrap_or(DEFAULT_MESSAGE_ROWS);
    let mut messages = Vec::new();
    let mut more = false;
    // Budget the redacted UTF-8 content across messages, newest first.
    let mut remaining = page.max_bytes.unwrap_or(if page.max_chars.is_some() {
        MAX_MESSAGE_BYTES
    } else {
        DEFAULT_HISTORY_BYTES
    });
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
            // Image-only messages still fit when the text budget is exhausted.
            if messages.len() == limit {
                more = true;
                break;
            }
            // Only the first row can be clipped to fit. Later rows move to the next page.
            let max_bytes = if messages.is_empty() {
                remaining
            } else {
                usize::MAX
            };
            let (item, bytes) = message(
                row,
                Some(page.max_chars.unwrap_or(MESSAGE_CHARS)),
                max_bytes,
            )?;
            if bytes > remaining {
                more = true;
                break;
            }
            remaining -= bytes;
            messages.push(item);
        }
    }
    messages.reverse();
    let next_id = more.then(|| messages[0]["message_id"].clone());
    let mut agents = rows(
        db,
        "SELECT json_object('id',subagent_id,'title',substr(json_extract(payload_json,'$.title'),1,?3),\
         'status',status,'child_thread_id',child_thread_id,\
         'model',substr(json_extract(payload_json,'$.model'),1,?4),\
         'started_at',substr(json_extract(payload_json,'$.startedAt'),1,?4),\
         'updated_at',updated_at,'completed_at',completed_at) \
         FROM orchestration_v2_projection_subagents \
         WHERE thread_id=?1 ORDER BY completed_at IS NULL DESC,updated_at DESC LIMIT ?2",
        params![
            id,
            SUBAGENT_ROWS as i64,
            MAX_TITLE_CHARS + REDACTION_LOOKAHEAD,
            SUBAGENT_FIELD_CHARS
        ],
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
        json!({"source":"t3","id":id,"messages":messages,"subagents":agents,
        "subagents_total":subagents_total,"subagents_truncated":subagents_truncated,"traces":traces,
        "next_before_id":next_id,"next_before_seq":more.then(||&traces[0]["seq"]),
        "next_before_trace_id":more.then(||&traces[0]["id"])}),
    )
}

#[cfg(test)]
mod image_ref_tests {
    use super::*;

    #[test]
    fn only_omitted_managed_images_are_promoted() {
        let route = fw_contract::ROUTE_MEDIA_LOCAL;
        let attached = attachment_path("already-attached");
        let visible = "![visible](media/here.png)";
        let text = format!(
            "{visible}\n![duplicate]({route}?path=media%2Fhere.png)\n\
             [attached]({attached})\n![bad]({attached}?key=value)\n\
             ![external](https://example.com/media/photo.png)\n![private](/private/unmanaged/x.png)\n\
             ![private]({route}?path=C%3A%2FUsers%2Fname%2Fa.png)\n\
             ![escape]({route}?path=media%2F..%2Fx.png)\n![bad](media/x.svg)\n\
             ![bad]({route}?path=media%2F%73k-123456789012345678901234.png)\n\
             ~~~\n![sample](media/code.png)\n~~~\n\
             ![private label](/v1/uploads/att-1.webp)\n\
             [same]({route}?path=%2Fv1%2Fuploads%2Fatt-1.webp)"
        );
        let mut item = json!({"attachments":[{"url":attached}]});
        add_image_refs(&mut item, &redact_secrets_only(&text), visible);
        assert_eq!(
            item["image_refs"],
            json!([format!("{route}?path=%2Fv1%2Fuploads%2Fatt-1.webp")])
        );
        let mut full = json!({});
        add_image_refs(&mut full, &text, &text);
        assert!(full.get("image_refs").is_none());
    }

    #[test]
    fn byte_clipping_keeps_bounded_refs_without_changing_revision_or_text() {
        let db = Connection::open_in_memory().unwrap();
        let links = (0..20)
            .map(|n| format!("![image]({})\n", attachment_path(&format!("a{n}"))))
            .collect::<String>();
        let text = format!("界界{links}");
        let read = |budget| {
            db.query_row("SELECT 't','m','assistant',1,?1,0,NULL", [&text], |row| {
                message(row, None, budget)
            })
            .unwrap()
        };
        let (small, charged) = read(5);
        let (full, _) = read(MAX_MESSAGE_BYTES);
        assert_eq!(charged, 5);
        assert_eq!(small["content"], "界");
        assert_eq!(small["truncated"], true);
        assert_eq!(
            small["image_refs"].as_array().unwrap().len(),
            MAX_MESSAGE_ATTACHMENTS
        );
        assert_eq!(small["content_revision"], full["content_revision"]);
        assert_eq!(full["content"], text);
        assert!(full.get("image_refs").is_none());
    }
}

//! Local projections of an owned T3 snapshot.
use super::*;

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
        let item = expanded_message(row)?;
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

// Saved rows are already redacted. Preserve the original revision, length
// and any links beyond the expansion cap. A later row never straddles pages.
pub(super) fn project_saved(row: &mut Value, limit: Option<usize>, remaining: &mut usize, first: bool) -> bool {
    let Some(Value::String(mut clean)) = row.get_mut("content").map(std::mem::take) else {
        return true;
    };
    let (prefix, _) = bound_redacted(&clean, limit);
    let bytes = prefix.len();
    if !first && bytes > *remaining {
        row["content"] = Value::String(clean);
        return false;
    }
    let clipped = truncate_utf8_bytes(prefix, *remaining);
    if clipped.len() < clean.len() {
        row["truncated"] = json!(true);
        add_image_refs(row, &clean, clipped);
        clean.truncate(clipped.len());
    }
    row["content"] = Value::String(clean);
    *remaining = remaining.saturating_sub(bytes);
    true
}

/// Only unanchored message pages describe the current tail. Reuse the same
/// validation and byte budget for browser polls and explicit limits.
pub(crate) struct RecentPage(Page);

impl RecentPage {
    pub(crate) fn parse(query: &str) -> Option<Self> {
        let page = Page::parse(query, false).ok()?;
        (page.before_id.is_none() && page.before_seq.is_none() && page.since.is_none()).then_some(Self(page))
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
        let chars = page.0.chars();
        if !project_saved(&mut projected, Some(chars), &mut remaining, i == 0) || &projected != live {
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
        let first = db.query_row(&sql, [id], expanded_message).optional()?;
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
        if &expanded_message(row)? != expected {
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
            let mut remaining = MAX_MESSAGE_BYTES;
            project_saved(row, None, &mut remaining, true);
            return Some(json_response(200, row));
        }
        Request::Thread(_, page) if page.before_seq.is_none() => page,
        _ => return None,
    };
    if !page.wants_traces() {
        data["traces"] = json!([]);
    }
    let rows = data.get_mut("messages")?.as_array_mut()?;
    let chars = page.chars();
    // The detached browser poll displays the entire saved transcript.
    // Explicit pages use the live row, byte and exclusive anchor rules.
    if let Some(anchor) = &page.since {
        if pages::saved_since(&mut data, anchor, &page).is_none() {
            return Some(error(409, "cursor_expired"));
        }
    } else if page.limit.is_none() && page.before_id.is_none() && page.max_bytes.is_none() {
        for row in rows {
            let mut remaining = MAX_MESSAGE_BYTES;
            project_saved(row, Some(chars), &mut remaining, true);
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
            if !project_saved(row, Some(chars), &mut remaining, start == end) {
                break;
            }
            start -= 1;
        }
        rows.drain(..start);
        let next = (start > 0).then(|| rows[0]["message_id"].clone());
        data["next_before_id"] = next.unwrap_or(Value::Null);
        if let Some(limit) = page.limit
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

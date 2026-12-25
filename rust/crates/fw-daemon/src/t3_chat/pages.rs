//! Optional slim pages. A request without these parameters keeps its original answer.
use super::{saved::project_saved, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Full,
    Summary,
}

impl View {
    pub(super) fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "full" => Ok(Self::Full),
            "summary" => Ok(Self::Summary),
            _ => Err("invalid_view"),
        }
    }
}

/// One page of the thread list. A summary leaves `recent_outputs` empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListPage {
    pub(crate) offset: u32,
    pub(crate) limit: usize,
    pub(crate) summary: bool,
}

impl Default for ListPage {
    fn default() -> Self {
        Self { offset: 0, limit: PAGE, summary: false }
    }
}

pub(super) fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit())
}

impl ListPage {
    pub(crate) fn parse(query: &str) -> Result<Self, &'static str> {
        let (mut offset, mut limit, mut view) = (None, None, None);
        if query.is_empty() {
            return Ok(Self::default());
        }
        for pair in query.split('&') {
            match pair.split_once('=').ok_or("invalid_query")? {
                ("offset", value) if offset.is_none() && digits(value) => {
                    offset = Some(value.parse().map_err(|_| "invalid_query")?);
                }
                ("limit", value) if limit.is_none() && digits(value) => {
                    limit = Some(
                        value.parse().ok().filter(|n| (1..=PAGE).contains(n)).ok_or("invalid_limit")?,
                    );
                }
                ("view", value) if view.is_none() => view = Some(View::parse(value)?),
                _ => return Err("invalid_query"),
            }
        }
        Ok(Self {
            offset: offset.unwrap_or(0),
            limit: limit.unwrap_or(PAGE),
            summary: view == Some(View::Summary),
        })
    }
}

/// Messages after `anchor`, oldest first. The caller has checked that the anchor exists.
/// Pass `next_since_position` as the next anchor until it is null.
pub(super) fn since(
    db: &Connection,
    id: &str,
    anchor: &str,
    page: &Page,
) -> rusqlite::Result<Value> {
    let limit = page.limit.unwrap_or(DEFAULT_MESSAGE_ROWS);
    let mut statement = db.prepare(&format!(
        "{MESSAGE_SELECT} WHERE thread_id=?1 AND (created_at,message_id) > (
            SELECT created_at,message_id FROM orchestration_v2_projection_messages
            WHERE thread_id=?1 AND message_id=?2)
         ORDER BY created_at,message_id LIMIT ?3"
    ))?;
    let mut rows = statement.query(params![id, anchor, limit as i64 + 1])?;
    let mut messages = Vec::new();
    let mut remaining = page.byte_budget();
    let mut more = false;
    while let Some(row) = rows.next()? {
        if messages.len() == limit {
            more = true;
            break;
        }
        // As in detail(), only the first row can be clipped to fit.
        let max_bytes = if messages.is_empty() { remaining } else { usize::MAX };
        let (item, bytes) = message(row, Some(page.chars()), max_bytes)?;
        if bytes > remaining {
            more = true;
            break;
        }
        remaining -= bytes;
        messages.push(item);
    }
    let mut data = detail_metadata(db, id, page)?;
    finish_since(&mut data, messages, more);
    Ok(data)
}

fn finish_since(data: &mut Value, messages: Vec<Value>, more: bool) {
    data["next_since_position"] = messages
        .last()
        .filter(|_| more)
        .map_or(Value::Null, |row| row["message_id"].clone());
    data["messages"] = Value::Array(messages);
}

/// The same page from a saved transcript. `None` means the anchor is unknown.
pub(super) fn saved_since(data: &mut Value, anchor: &str, page: &Page) -> Option<()> {
    let mut rows = std::mem::take(data["messages"].as_array_mut()?);
    let start = rows.iter().position(|row| row["message_id"] == anchor)? + 1;
    let mut messages: Vec<Value> = Vec::new();
    let mut remaining = page.byte_budget();
    let mut more = false;
    for mut row in rows.drain(start..) {
        if messages.len() == page.limit.unwrap_or(DEFAULT_MESSAGE_ROWS)
            || !project_saved(&mut row, Some(page.chars()), &mut remaining, messages.is_empty())
        {
            more = true;
            break;
        }
        messages.push(row);
    }
    finish_since(data, messages, more);
    data["next_before_id"] = Value::Null;
    data["traces"] = json!([]);
    Some(())
}

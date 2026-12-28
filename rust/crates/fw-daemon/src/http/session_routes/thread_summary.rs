//! Metadata-only bootstrap pages. The cursor describes a single filtered snapshot.
//! Restart from page one on drift, even when the boundary row itself still exists.
use super::*;
use crate::{host_label::{OnHost, here}, threads::ThreadMetadata};

#[cfg(test)]
mod tests;

const MAX_ROWS: usize = 250;
const MAX_BYTES: usize = 512 * 1024;
const OFFSET_HEX_LEN: usize = 16;
const CURSOR_LEN: usize = OFFSET_HEX_LEN + 2 * blake3::OUT_LEN;

pub(super) fn respond(
    head: &Head<'_>,
    svc: &SessionService,
    query: &ThreadsListQuery,
    load_children: impl FnOnce(Option<&crate::threads::DelegateIndex>) -> Vec<Value>,
) -> Response {
    let start = match query.cursor.as_deref() {
        None => 0,
        Some(value) => match cursor_offset(value) {
            Some(offset) => offset,
            None => return error(400, "invalid_thread_list_cursor"),
        },
    };
    let rows = match svc.read_store().and_then(|store| {
        store
            .list_summaries(query.project.as_deref(), query.archived)
            .map_err(Into::into)
    }) {
        Ok(rows) => rows,
        Err(err) => return map_service_error(err),
    };
    // Counts stay out of the cursor digest: a finishing worker must not expire a page.
    let index = delegate_pages::index(svc);
    let children =
        if query.include_children && query.project.is_none() && query.archived != Some(true) {
            load_children(index.as_deref())
        } else {
            Vec::new()
        };
    let result = page_as(
        &arrange(&rows, &children, query.children_last),
        query,
        start,
        |row| match row {
            SummaryRow::Child(link) => ShownRow::Child(link),
            SummaryRow::Native(row) => {
                let counts = index.as_ref().map(|index| index.counts(&row.id));
                ShownRow::Native {
                    row: here(row),
                    subthread_total: counts.map(|(total, _)| total),
                    subthread_running: counts.map(|(_, running)| running),
                }
            }
        },
    );
    match result {
        Ok(body) => tagged_json(head, body, "private, no-cache"),
        Err(response) => response,
    }
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum SummaryRow<'a> {
    Native(&'a ThreadMetadata),
    Child(&'a Value),
}

/// A row as sent. The counts are absent when the delegate store cannot be read.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum ShownRow<'a> {
    Native {
        #[serde(flatten)]
        row: OnHost<&'a ThreadMetadata>,
        #[serde(skip_serializing_if = "Option::is_none")]
        subthread_total: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        subthread_running: Option<usize>,
    },
    Child(&'a Value),
}

// Preserve each source's stable order. Unless links go last, alternate before
// slicing so a page may end on either kind of row, even with limit=1 or a
// byte-boundary split.
fn arrange<'a>(
    rows: &'a [ThreadMetadata],
    children: &'a [Value],
    children_last: bool,
) -> Vec<SummaryRow<'a>> {
    // Only index the bounded projection. Native IDs always win, even on later pages.
    let mut ids: std::collections::HashSet<_> = children
        .iter()
        .filter_map(|child| child["id"].as_str())
        .collect();
    for row in rows {
        ids.remove(row.id.as_str());
    }
    let mut links = children
        .iter()
        .filter(|child| {
            child.get("messages").is_none()
                && child.get("clear_events").is_none()
                && child["id"].as_str().is_some_and(|id| ids.remove(id))
        })
        .map(SummaryRow::Child);
    let mut mixed = Vec::with_capacity(rows.len() + children.len());
    for row in rows {
        mixed.push(SummaryRow::Native(row));
        if !children_last && let Some(link) = links.next() {
            mixed.push(link);
        }
    }
    mixed.extend(links);
    mixed
}

fn cursor_offset(value: &str) -> Option<usize> {
    if value.len() != CURSOR_LEN || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    usize::from_str_radix(&value[..OFFSET_HEX_LEN], 16)
        .ok()
        .filter(|&n| n > 0)
}

fn cursor(snapshot: &blake3::Hasher, offset: usize) -> String {
    let digest = snapshot
        .clone()
        .update(&(offset as u64).to_be_bytes())
        .finalize();
    format!("{offset:016x}{digest}")
}

fn encode<T: serde::Serialize>(rows: &[T], next_cursor: Option<&str>, total: usize) -> Vec<u8> {
    #[derive(serde::Serialize)]
    struct Page<'a, T> {
        schema_version: u8,
        threads: &'a [T],
        next_cursor: Option<&'a str>,
        has_more: bool,
        /// Every row that matches the filters, across all pages.
        total: usize,
    }
    serde_json::to_vec(&Page {
        schema_version: SCHEMA_VERSION,
        threads: rows,
        next_cursor,
        has_more: next_cursor.is_some(),
        total,
    })
    .expect("serializable thread summary page")
}

fn page_as<'a, T: serde::Serialize, R: serde::Serialize>(
    rows: &'a [T],
    query: &ThreadsListQuery,
    start: usize,
    show: impl Fn(&'a T) -> R,
) -> Result<Vec<u8>, Response> {
    // Include every visible field, filter and the requested limit. Hash straight
    // into the digest so a full serialized list is never allocated.
    // A one-page bootstrap with no incoming cursor needs no snapshot digest.
    let snapshot = std::cell::LazyCell::new(|| {
        let mut hash = blake3::Hasher::new();
        serde_json::to_writer(
            &mut hash,
            &(
                if query.include_children {
                    "thread-summary-children-v1"
                } else {
                    "thread-summary-v1"
                },
                &query.project,
                query.archived,
                query.limit,
                rows,
            ),
        )
        .expect("serializable thread summaries");
        hash
    });
    if let Some(token) = &query.cursor
        && (start >= rows.len() || *token != cursor(&snapshot, start))
    {
        return Err(error(409, "cursor_expired"));
    }

    let limit = query.limit.unwrap_or(MAX_ROWS).min(MAX_ROWS);
    // Use the real envelope sizes, including the fixed-width cursor, and count
    // escaped UTF-8 bytes and array separators. Never advance past a row that did not fit.
    let ongoing = encode::<R>(&[], Some(&"0".repeat(CURSOR_LEN)), rows.len()).len();
    let terminal = encode::<R>(&[], None, rows.len()).len();
    let mut bytes = 0;
    let mut end = start;
    let mut shown = Vec::new();
    let mut scratch = Vec::new();
    for row in rows[start..].iter().take(limit) {
        scratch.clear();
        let row = show(row);
        serde_json::to_writer(&mut scratch, &row).expect("serializable thread summary");
        let envelope = if end + 1 == rows.len() {
            terminal
        } else {
            ongoing
        };
        bytes += scratch.len() + usize::from(end != start);
        if envelope + bytes > query.max_bytes.unwrap_or(MAX_BYTES).min(MAX_BYTES) {
            if end == start {
                return Err(error(413, "thread_summary_exceeds_page_limit"));
            }
            break;
        }
        end += 1;
        shown.push(row);
    }
    let next = (end < rows.len()).then(|| cursor(&snapshot, end));
    let body = encode(&shown, next.as_deref(), rows.len());
    // The row loop never runs for an empty page, so bound the envelope itself.
    if body.len() > query.max_bytes.unwrap_or(MAX_BYTES).min(MAX_BYTES) {
        return Err(error(413, "thread_summary_exceeds_page_limit"));
    }
    Ok(body)
}

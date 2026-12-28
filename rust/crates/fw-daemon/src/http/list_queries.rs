//! HTTP list queries (extracted from `http.rs`).

use super::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThreadPageCursor {
    pub(super) thread_id: String,
    pub(super) clear_generation: String,
    pub(super) before_id: String,
}

pub(super) struct ThreadPageQuery {
    pub(super) max_bytes: usize,
    pub(super) max_rows: usize,
    pub(super) cursor: Option<String>,
    pub(super) preview: bool,
    pub(super) include_delegates: bool,
    pub(super) subthreads: SubthreadQuery,
}

/// Newest finished subthreads sent with a thread, on top of its running ones.
pub(super) const DEFAULT_SUBTHREADS: usize = 20;
pub(super) const MAX_SUBTHREADS: usize = 100;

pub(super) struct SubthreadQuery {
    pub(super) limit: usize,
    pub(super) cursor: Option<crate::threads::DelegateKey>,
}

impl Default for SubthreadQuery {
    fn default() -> Self {
        Self { limit: DEFAULT_SUBTHREADS, cursor: None }
    }
}

pub(super) fn thread_page_query(query: Option<&str>) -> Result<Option<ThreadPageQuery>, &'static str> {
    let query = query.unwrap_or_default();
    if query == "full=1" { return Ok(None); }
    let mut preview = false;
    let mut include_delegates = true;
    let mut max_bytes = None;
    let mut cursor = None;
    let mut subthreads_limit = None;
    let mut subthreads_cursor = None;
    for pair in query.split('&').filter(|_| !query.is_empty()) {
        let Some((key, value)) = pair.split_once('=') else { return Err("invalid_query_parameter") };
        match key {
            "preview" if value == "1" && !preview => preview = true,
            "include_delegates" if value == "0" && include_delegates => include_delegates = false,
            "include_delegates" => return Err("invalid_query_parameter"),
            "max_bytes" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_thread_page_limit")?;
                if !(1..=THREAD_PAGE_MAX_BYTES).contains(&parsed) || max_bytes.replace(parsed).is_some() {
                    return Err("invalid_thread_page_limit");
                }
            }
            "cursor" => {
                if value.is_empty() || cursor.replace(value.to_owned()).is_some() {
                    return Err("invalid_thread_page_cursor");
                }
            }
            "subthreads_limit" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_subthreads_limit")?;
                if !(1..=MAX_SUBTHREADS).contains(&parsed) || subthreads_limit.replace(parsed).is_some() {
                    return Err("invalid_subthreads_limit");
                }
            }
            "subthreads_cursor" => {
                let key = crate::threads::DelegateKey::decode(value).ok_or("invalid_subthreads_cursor")?;
                if subthreads_cursor.replace(key).is_some() {
                    return Err("invalid_subthreads_cursor");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    let paged = subthreads_limit.is_some() || subthreads_cursor.is_some();
    if !include_delegates && paged {
        return Err("invalid_query_parameter");
    }
    if !include_delegates && (preview || cursor.is_none()) {
        return Err("invalid_query_parameter");
    }
    let (max_bytes, max_rows) = match (preview, max_bytes) {
        (true, Some(_)) => return Err("invalid_query_parameter"),
        (true, None) => (usize::MAX, 1),
        (false, Some(bytes)) => (bytes, usize::MAX),
        (false, None) => (THREAD_PAGE_MAX_BYTES, 20),
    };
    // A preview leaves subthreads out unless the caller pages through them.
    let include_delegates = include_delegates && (!preview || paged);
    let subthreads = SubthreadQuery {
        limit: subthreads_limit.unwrap_or(DEFAULT_SUBTHREADS),
        cursor: subthreads_cursor,
    };
    Ok(Some(ThreadPageQuery { max_bytes, max_rows, cursor, preview, include_delegates, subthreads }))
}

pub(super) fn thread_tail_query(query: Option<&str>) -> Result<(usize, Option<String>), &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok((THREAD_PAGE_MAX_BYTES, None));
    };
    let mut max_bytes = None;
    let mut before_id = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else { return Err("invalid_query_parameter") };
        match key {
            "max_bytes" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_thread_page_limit")?;
                if !(1..=THREAD_PAGE_MAX_BYTES).contains(&parsed) || max_bytes.replace(parsed).is_some() {
                    return Err("invalid_thread_page_limit");
                }
            }
            "before_id" => {
                if validate_id(value).is_err() || before_id.replace(value.to_owned()).is_some() {
                    return Err("invalid_thread_page_cursor");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((max_bytes.unwrap_or(THREAD_PAGE_MAX_BYTES), before_id))
}

const MAX_THREAD_LIST_CURSOR_BYTES: usize = 4 * 1024;
/// Rows in a page when the caller names neither a view nor a limit.
const DEFAULT_THREAD_LIST_ROWS: usize = 100;

#[derive(Default)]
pub(super) struct ThreadsListQuery {
    pub(super) max_bytes: Option<usize>,
    pub(super) project: Option<String>,
    pub(super) limit: Option<usize>,
    pub(super) archived: Option<bool>,
    pub(super) summary: bool,
    pub(super) include_children: bool,
    /// Keep child links after every thread instead of mixing them in.
    pub(super) children_last: bool,
    pub(super) cursor: Option<String>,
}

pub(super) fn threads_list_query(query: Option<&str>) -> Result<ThreadsListQuery, &'static str> {
    let query = query.unwrap_or_default();
    let mut result = ThreadsListQuery::default();
    let mut view = None;
    for pair in query.split('&').filter(|_| !query.is_empty()) {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "view" => {
                if !matches!(value, "full" | "summary") {
                    return Err("invalid_view");
                }
                if view.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "max_bytes" => {
                let bytes = value.parse::<usize>().map_err(|_| "invalid_max_bytes")?;
                if bytes == 0 || result.max_bytes.replace(bytes).is_some() {
                    return Err("invalid_max_bytes");
                }
            }
            "include_children" => {
                if value != "1" {
                    return Err("invalid_query_parameter");
                }
                if result.include_children {
                    return Err("duplicate_query_parameter");
                }
                result.include_children = true;
            }
            "cursor" => {
                if value.is_empty() || value.len() > MAX_THREAD_LIST_CURSOR_BYTES
                    || !value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err("invalid_thread_list_cursor");
                }
                if result.cursor.replace(value.to_owned()).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "project" => {
                validate_thread_project_id(value).map_err(|_| "invalid_project_id")?;
                if result.project.replace(value.to_owned()).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "limit" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
                if !(1..=1000).contains(&parsed) || result.limit.replace(parsed).is_some() {
                    return Err("invalid_limit");
                }
            }
            "archived" => {
                let archived = value.parse::<bool>().map_err(|_| "invalid_archived")?;
                if result.archived.replace(archived).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    // Message bodies are opt-in: one busy thread holds megabytes of them.
    result.summary = view != Some("full");
    if view.is_none() && result.limit.is_none() {
        // The unfiltered list has always carried child links, after its threads.
        result.children_last = !result.include_children;
        result.include_children |= result.project.is_none() && result.archived != Some(true);
        result.limit = Some(DEFAULT_THREAD_LIST_ROWS);
    }
    if (result.include_children || result.max_bytes.is_some()) && !result.summary {
        return Err("invalid_query_parameter");
    }
    if !result.summary && result.cursor.is_some() {
        return Err("invalid_thread_list_cursor");
    }
    Ok(result)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SchedulesListQuery {
    pub(super) category: Option<ScheduleCategory>,
    pub(super) compact: bool,
}

pub(super) fn schedules_list_query(query: Option<&str>) -> Result<SchedulesListQuery, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(SchedulesListQuery::default());
    };
    let mut category = None;
    let mut compact = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "category" => {
                let parsed = match value {
                    "autopilot" => ScheduleCategory::Autopilot,
                    "model_calibration" => ScheduleCategory::ModelCalibration,
                    "custom" => ScheduleCategory::Custom,
                    "custom_loop_improvement" => ScheduleCategory::CustomLoopImprovement,
                    "custom_loop_autopilot" => ScheduleCategory::CustomLoopAutopilot,
                    _ => return Err("invalid_category"),
                };
                if category.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "compact" => {
                let parsed = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_compact"),
                };
                if compact.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(SchedulesListQuery {
        category,
        compact: compact.unwrap_or(false),
    })
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 15) as usize] as char);
    }
    out
}

pub(super) fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    value.as_bytes().chunks(2).map(|pair| {
        if pair.len() != 2 { return None; }
        let digit = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
        Some(digit(pair[0])? * 16 + digit(pair[1])?)
    }).collect()
}

pub(super) fn decode_thread_page_cursor(
    thread_id: &str,
    encoded: &str,
) -> Result<ThreadPageCursor, Response> {
    let bytes = hex_decode(encoded).ok_or_else(|| error(400, "invalid_thread_page_cursor"))?;
    let cursor: ThreadPageCursor =
        serde_json::from_slice(&bytes).map_err(|_| error(400, "invalid_thread_page_cursor"))?;
    if cursor.thread_id != thread_id {
        return Err(error(409, "cursor_thread_mismatch"));
    }
    if validate_id(&cursor.before_id).is_err() {
        return Err(error(409, "cursor_expired"));
    }
    Ok(cursor)
}

pub(super) fn thread_page_from_tail(
    page: crate::threads::ThreadTailPage,
    cursor: Option<&ThreadPageCursor>,
) -> Result<serde_json::Value, Response> {
    let generation = page
        .thread
        .clear_events
        .last()
        .map(|event| event.handoff_message_id.as_str())
        .unwrap_or("");
    if let Some(cursor) = cursor
        && cursor.clear_generation != generation
    {
        return Err(error(409, "cursor_expired"));
    }
    let older_cursor = if page.has_more {
        page.oldest_message_id.as_ref().map(|before_id| {
            let value = ThreadPageCursor {
                thread_id: page.thread.id.clone(),
                clear_generation: generation.to_owned(),
                before_id: before_id.clone(),
            };
            hex_encode(&serde_json::to_vec(&value).expect("thread page cursor serializes"))
        })
    } else {
        None
    };
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "thread": crate::host_label::here(&page.thread),
        "older_cursor": older_cursor,
        "has_more": page.has_more,
    }))
}

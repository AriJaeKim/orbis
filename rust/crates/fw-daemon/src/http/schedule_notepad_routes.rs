//! `/v1/schedules/{id}/notepad`: read, write and clear one schedule's notes.

use super::*;
use crate::schedules::{MAX_NOTEPAD_VALUE_BYTES, ScheduleStore};

/// Largest accepted `PUT` body: a full value at its worst JSON escaping, plus the key.
pub(super) const MAX_NOTEPAD_WRITE_BODY_BYTES: usize = 6 * MAX_NOTEPAD_VALUE_BYTES + 4 * 1024;

/// Which notes a `DELETE` names. An unqualified delete is refused, never a clear.
fn removal_target(query: Option<&str>) -> Result<Option<String>, &'static str> {
    let query = query.ok_or("notepad_key_required")?;
    match query.split_once('=') {
        Some(("all", "true")) => Ok(None),
        Some(("key", raw)) if !raw.contains('&') => decode_query_component(raw).map(Some),
        _ => Err("invalid_query"),
    }
}

pub(super) fn respond_schedule_notepad(
    id: &str,
    head: &Head<'_>,
    store: &ScheduleStore,
    now_ms: i64,
) -> Response {
    if head.method != "DELETE" && head.query.is_some() {
        return error(400, "query_not_supported");
    }
    let result = match head.method {
        "GET" | "HEAD" => store.notepad(id),
        "PUT" => {
            let input: fw_contract::schedule_state::SetScheduleNote =
                match parse_json_body_with_limit(head.body, MAX_NOTEPAD_WRITE_BODY_BYTES) {
                    Ok(input) => input,
                    Err(response) => return response,
                };
            store.notepad_set(id, &input.key, &input.value, now_ms)
        }
        "DELETE" => match removal_target(head.query) {
            Ok(key) => store.notepad_remove(id, key.as_deref()),
            Err(code) => return error(400, code),
        },
        _ => {
            let allow = allowed_methods(Resource::ScheduleNotepad(id));
            return error_with_allow(405, "method_not_allowed", Some(allow));
        }
    };
    match result {
        Ok(notepad) => schedule_response(200, "notepad", &notepad),
        Err(ScheduleError::InvalidInput(_)) => error(400, "invalid_notepad_entry"),
        Err(err) => map_schedule_error(err),
    }
}

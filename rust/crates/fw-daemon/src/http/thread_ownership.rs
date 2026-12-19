//! Local ownership of bridge records. Project writers serialize ownership changes.
//! Raw T3 identifiers are map keys only and never become filesystem paths.
use super::*;
use crate::{live_routes::LiveServices, storage, t3_chat};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

type Links = BTreeMap<String, Value>;
type Result<T> = std::result::Result<T, Response>;
const LINKS: &str = "t3-thread-links.json";
const MAX_BYTES: usize = 16 * 1024 * 1024;

fn root(svc: &SessionService) -> Result<PathBuf> {
    Ok(svc
        .thread_store()
        .lock()
        .map_err(|_| error(500, "thread_lock"))?
        .state_dir()
        .to_owned())
}
fn failed() -> Response {
    error(500, "thread_ownership_failed")
}
fn links(dir: &Path) -> Result<Links> {
    let path = dir.join(LINKS);
    if !storage::regular_exists_no_follow(&path).map_err(|_| failed())? {
        return Ok(Links::new());
    }
    serde_json::from_slice(&storage::read(&path, MAX_BYTES).map_err(|_| failed())?)
        .map_err(|_| failed())
}

/// Active local T3 assignments, using the same IDs as project thread rows.
pub(super) fn project_thread_ids(dir: &Path, project: &str) -> Result<Vec<String>> {
    Ok(links(dir)?
        .into_iter()
        .filter(|(id, row)| {
            row["project_id"] == project
                && row["deleted"] != true
                && row["archived"] != true
                && t3_chat::valid(id)
        })
        .map(|(id, _)| format!("t3:{id}"))
        .collect())
}

fn previous_t3(project: &Value) -> Option<&str> {
    project["orchestrator_thread_id"]
        .as_str()
        .or_else(|| project["mainThreadId"].as_str())?
        .strip_prefix("t3:")
}

// A manual link belongs to projects.json. Only the appointment owns this
// override, so releasing it must leave the snapshot and local edits intact.
fn release(records: &mut Links, id: &str, project: &Value) -> bool {
    if let Some(row) = records.get_mut(id)
        && row["project_id"] == project["id"]
        && let Some(fields) = row.as_object_mut()
    {
        return fields.remove("project_id").is_some();
    }
    false
}

fn clear_t3(dir: &Path, project: &Value) -> Result<()> {
    if let Some(previous) = previous_t3(project) {
        let mut records = links(dir)?;
        if release(&mut records, previous, project) {
            save(&dir.join(LINKS), &records)?;
        }
    }
    Ok(())
}

fn save(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| failed())?;
    if bytes.len() > MAX_BYTES {
        return Err(error(413, "thread_store_full"));
    }
    storage::atomic(path, &bytes, None).map_err(|_| failed())
}
fn snapshot(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("t3-history-{}.json", blake3::hash(id.as_bytes())))
}
fn own(
    dir: &Path,
    live: Option<&LiveServices>,
    id: &str,
    patch: ThreadPatch,
    project: Option<&Value>,
) -> Result<Value> {
    if !t3_chat::valid(id) {
        return Err(error(400, "invalid_id"));
    }
    let mut records = links(dir)?;
    if let Some(project) = project
        && let Some(previous) = previous_t3(project)
    {
        release(&mut records, previous, project);
    }
    let row = records.entry(id.to_owned()).or_insert(json!({}));
    if row["deleted"] == true {
        return Err(error(404, "thread_deleted"));
    }
    let db = live
        .and_then(|l| l.bridge_userdata.as_deref())
        .and_then(|p| t3_chat::open(p).ok());
    if let Some(db) = db
        && db
            .prepare(&format!("SELECT 1{} AND t.thread_id=?1", t3_chat::ACTIVE))
            .and_then(|mut s| s.exists([id]))
            .map_err(|_| failed())?
    {
        let detail = t3_chat::history::saved_detail(&db, id, MAX_BYTES)
            .map_err(|_| failed())?
            .ok_or_else(|| error(413, "thread_history_too_large"))?;
        save(&snapshot(dir, id), &detail)?;
        let title:String=db.query_row("SELECT coalesce(substr(title,1,160),'') FROM orchestration_v2_projection_threads WHERE thread_id=?1",[id],|r|r.get(0)).map_err(|_|failed())?;
        row["original_title"] = json!(crate::harness_api::redact_text(&title));
    } else if row["original_title"].is_null() {
        return Err(error(400, "unknown_t3_thread"));
    }
    if let Some(title) = patch.title {
        row["title"] =
            json!(crate::threads::validate_title(&title).map_err(|_| error(400, "invalid_title"))?)
    }
    for (key, value) in [
        ("pinned", patch.pinned),
        ("starred", patch.starred),
        ("archived", patch.archived),
    ] {
        if let Some(value) = value {
            row[key] = json!(value)
        }
    }
    if let Some(project) = project {
        row["project_id"] = project["id"].clone()
    }
    let mut result = row.clone();
    result["id"] = json!(format!("t3:{id}"));
    if result["title"].is_null() {
        result["title"] = result["original_title"].clone()
    }
    save(&dir.join(LINKS), &records)?;
    Ok(result)
}

pub(super) fn appoint(
    dir: &Path,
    live: Option<&LiveServices>,
    svc: &SessionService,
    rows: &[Value],
    i: usize,
    value: &Value,
) -> Result<()> {
    if value.is_null() {
        return clear_t3(dir, &rows[i]);
    }
    let invalid = || error(400, "invalid_orchestrator");
    let tid = value.as_str().ok_or_else(invalid)?;
    let project = rows[i]["id"].as_str().ok_or_else(invalid)?;
    if tid == crate::threads::MAIN_CONSOLE_THREAD_ID
        || rows
            .iter()
            .enumerate()
            .any(|(j, p)| j != i && p["orchestrator_thread_id"] == tid)
    {
        return Err(invalid());
    }
    if let Some(id) = tid.strip_prefix("t3:") {
        own(
            dir,
            live,
            id,
            ThreadPatch {
                archived: Some(false),
                ..Default::default()
            },
            Some(&rows[i]),
        )?;
    } else {
        let thread = svc.get_thread(tid).map_err(|_| invalid())?;
        // The project write commits the appointment. ThreadStore resolves it
        // on read, so a failed PATCH cannot leave a second, partial binding.
        if thread.archived
            || crate::threads::is_main_console(&thread)
            || !matches!(thread.role.as_deref(), None | Some(crate::threads::PROJECT_FEED_ROLE))
            || thread.project_id.as_deref().is_some_and(|p| p != project)
            || rows
                .iter()
                .enumerate()
                .any(|(j, p)| j != i && p["mainThreadId"] == tid)
        {
            return Err(invalid());
        }
        clear_t3(dir, &rows[i])?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "native_appointment_tests.rs"]
mod native_appointment_tests;

fn unlink(dir: &Path, tid: &str) -> Result<()> {
    let path = dir.join("projects.json");
    let mut rows = projects::read_projects(&path)?;
    let mut changed = false;
    for p in &mut rows {
        let before = p["threads"].as_array().map(Vec::len);
        if let Some(items) = p["threads"].as_array_mut() {
            items.retain(|t| t["id"] != tid && t["thread_id"] != tid)
        }
        let appointed = p["orchestrator_thread_id"] == tid || p["mainThreadId"] == tid;
        if appointed {
            p["orchestrator_thread_id"] = Value::Null;
            p["mainThreadId"] = Value::Null;
        }
        if appointed || before != p["threads"].as_array().map(Vec::len) {
            p["revision"] = json!(p["revision"].as_u64().unwrap_or_default().saturating_add(1));
            changed = true;
        }
    }
    if changed {
        save(&path, &rows)?
    }
    Ok(())
}
pub(super) fn delete_native(svc: &SessionService, id: &str) -> Result<()> {
    let dir = root(svc)?;
    let _guard = projects::lock_writer(&dir)?;
    svc.delete_thread(id).map_err(map_service_error)?;
    unlink(&dir, id)
}
pub(super) fn external(
    svc: &SessionService,
    live: Option<&LiveServices>,
    head: &Head,
    id: &str,
) -> Response {
    (|| -> Result<Response> {
        if !t3_chat::valid(id) {
            return Err(error(400, "invalid_id"));
        }
        let dir = root(svc)?;
        let _guard = projects::lock_writer(&dir)?;
        match head.method {
            "PATCH" => {
                let patch = parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES)?;
                let thread = own(&dir, live, id, patch, None)?;
                Ok(json_response(200, &json!({"thread":thread})))
            }
            "DELETE" => {
                let mut records = links(&dir)?;
                records.insert(id.to_owned(), json!({"deleted":true}));
                save(&dir.join(LINKS), &records)?;
                unlink(&dir, &format!("t3:{id}"))?;
                storage::remove_if_present(&snapshot(&dir, id)).map_err(|_| failed())?;
                Ok(json_response(200, &json!({"ok":true})))
            }
            _ => Err(error(400, "use_t3_history")),
        }
    })()
    .unwrap_or_else(|e| e)
}

fn overlay(data: &mut Value, records: &Links) {
    for (key, field) in [
        ("threads", "id"),
        ("outputs", "thread_id"),
        ("subagents", "child_thread_id"),
        ("leases", "thread_id"),
        ("t3_leases", "thread_id"),
        ("t3_subagents", "child_thread_id"),
    ] {
        if let Some(rows) = data.get_mut(key).and_then(Value::as_array_mut) {
            rows.retain_mut(|row| {
                let Some(link) = row[field].as_str().and_then(|id| records.get(id)) else {
                    return true;
                };
                if link["deleted"] == true {
                    return false;
                }
                for name in ["title", "pinned", "starred", "archived", "project_id"] {
                    if let Some(value) = link.get(name) {
                        row[name] = value.clone()
                    }
                }
                key == "threads" || link["archived"] != true
            });
        }
    }
}

// respond() validates the history query before returning either 200 or 404.
// Only a bare detail read or a per-message display cap is a recent poll.
fn recent_chars(head: &Head, target: t3_chat::Target) -> Option<usize> {
    if head.method != "GET" || !matches!(target, t3_chat::Target::Thread(raw) if !raw.contains('/'))
    {
        return None;
    }
    match head.query {
        None | Some("") => Some(usize::MAX),
        Some(query) => decode_query_component(query.strip_prefix("max_chars=")?)
            .ok()?
            .parse()
            .ok(),
    }
}

fn saved_history(dir: &Path, id: &str) -> Result<Value> {
    let bytes = storage::read(&snapshot(dir, id), MAX_BYTES).map_err(|_| failed())?;
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

// Project only the in-memory copy. Keep total_chars and any prior truncation.
fn limit_messages(rows: &mut [Value], max_chars: usize) {
    if max_chars == usize::MAX {
        return;
    }
    for row in rows {
        if let Some(Value::String(text)) = row.get_mut("content")
            && text.len() > max_chars
            && let Some((end, _)) = text.char_indices().nth(max_chars)
        {
            text.truncate(end);
            row["truncated"] = json!(true);
        }
    }
}

// Refresh only on new or changed messages. Recheck ownership under the
// writer lock so a late bridge response cannot undo a concurrent delete.
fn refresh_history(
    dir: &Path,
    id: &str,
    data: &Value,
    max_chars: usize,
    live: Option<&LiveServices>,
) -> Result<()> {
    let mut saved = saved_history(dir, id)?;
    let latest = data["messages"].as_array().ok_or_else(failed)?;
    if let Some(rows) = saved.get_mut("messages").and_then(Value::as_array_mut)
        && let Some(start) = rows.len().checked_sub(latest.len())
    {
        let tail = &mut rows[start..];
        limit_messages(tail, max_chars);
        if tail == latest.as_slice() {
            return Ok(());
        }
    }
    let _guard = projects::lock_writer(dir)?;
    if links(dir)?.get(id).is_none_or(|row| row["deleted"] == true) {
        return Err(error(404, "thread_deleted"));
    }
    // Re-read every page via saved_detail, never persist the browser's preview.
    own(dir, live, id, ThreadPatch::default(), None)?;
    Ok(())
}

pub(super) fn inventory(svc: Option<&SessionService>, mut data: Value) -> Response {
    if let Some(svc) = svc {
        let Ok(records) = root(svc).and_then(|dir| links(&dir)) else {
            return failed();
        };
        overlay(&mut data, &records);
    }
    json_response(200, &data)
}

pub(super) fn bridge(
    svc: Option<&SessionService>,
    head: &Head,
    target: t3_chat::Target,
    live: Option<&LiveServices>,
    read: impl FnOnce() -> Response,
) -> Response {
    let Some(svc) = svc else { return read() };
    let Ok(dir) = root(svc) else { return failed() };
    let Ok(records) = links(&dir) else {
        return failed();
    };
    if records.is_empty() {
        return read();
    }
    let id = if let t3_chat::Target::Thread(raw) = target {
        decode_query_component(raw.split('/').next().unwrap_or_default()).ok()
    } else {
        None
    };
    let link = id.as_ref().and_then(|id| records.get(id));
    if link.is_some_and(|r| r["deleted"] == true) {
        return error(404, "thread_deleted");
    }
    let resp = read();
    if head.method == "POST" {
        return resp;
    }
    let recent = recent_chars(head, target);
    if resp.status == 404
        && let Some(id) = id.as_deref()
        && link.is_some()
        && let Some(max_chars) = recent
    {
        let Ok(mut data) = saved_history(&dir, id) else {
            return failed();
        };
        let Some(messages) = data.get_mut("messages").and_then(Value::as_array_mut) else {
            return failed();
        };
        limit_messages(messages, max_chars);
        data["detached"] = json!(true);
        for key in ["next_before_id", "next_before_seq", "next_before_trace_id"] {
            data[key] = Value::Null
        }
        overlay(&mut data, &records);
        return json_response(200, &data);
    }
    if resp.status != 200 {
        return resp;
    }
    let Ok(mut data) = serde_json::from_slice::<Value>(&resp.body) else {
        return failed();
    };
    if let Some(max_chars) = recent
        && link.is_some()
        && let Some(id) = id.as_deref()
        && data["id"] == id
        && data["messages"].is_array()
        && let Err(response) = refresh_history(&dir, id, &data, max_chars, live)
    {
        return response;
    }
    overlay(&mut data, &records);
    if target == t3_chat::Target::Threads
        && head.query.is_none_or(|q| q == "offset=0")
        && let Some(db) = live
            .and_then(|l| l.bridge_userdata.as_deref())
            .and_then(|p| t3_chat::open(p).ok())
        && let Some(rows) = data["threads"].as_array_mut()
    {
        for (id, link) in &records {
            if link["deleted"] == true || rows.iter().any(|t| t["id"] == *id) {
                continue;
            }
            if let Ok(false) = db
                .prepare(&format!("SELECT 1{} AND t.thread_id=?1", t3_chat::ACTIVE))
                .and_then(|mut s| s.exists([id]))
            {
                let mut row = link.clone();
                row["id"] = json!(id);
                row["source"] = json!("t3");
                row["detached"] = json!(true);
                row["status"] = json!("detached");
                if row["title"].is_null() {
                    row["title"] = row["original_title"].clone()
                }
                rows.push(row);
            }
        }
    }
    json_response(200, &data)
}

#[cfg(test)]
#[path = "thread_ownership_tests.rs"]
mod tests;

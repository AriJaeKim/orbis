//! Local ownership of bridge records. Project writers serialize ownership changes.
//! Raw T3 identifiers are map keys only and never become filesystem paths.
use super::*;
use crate::{live_routes::LiveServices, storage, t3_chat};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

mod images;

type Links = BTreeMap<String, Value>;
type Result<T> = std::result::Result<T, Response>;
const OVERSIZED: &str = "_history_oversized";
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
pub(super) fn links(dir: &Path) -> Result<Links> {
    // This check runs outside the thread mutex. Writers have already
    // reconciled the marker when they acquired the project sidecar.
    if storage::regular_exists_no_follow(&dir.join(APPOINTMENT)).map_err(|_| failed())? {
        let _guard = projects::lock_writer(dir)?;
    }
    let path = dir.join(LINKS);
    if !storage::regular_exists_no_follow(&path).map_err(|_| failed())? {
        return Ok(Links::new());
    }
    serde_json::from_slice(&storage::read(&path, MAX_BYTES).map_err(|_| failed())?)
        .map_err(|_| failed())
}

/// Active local T3 assignments, using the same IDs as project thread rows.
#[cfg(test)]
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

// The project registry is the commit point. A crash before its replacement
// discards the prepared changes. A crash after it replays them under the
// same sidecar lock before another writer or ownership read can proceed.
const APPOINTMENT: &str = "t3-appointment.pending.json";
const INTENT_LIMIT: usize = 2 * MAX_BYTES + 4096;

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct Change {
    records: Links,
    history: Option<(String, Value)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remove_history: Option<String>,
    // Never put image bytes or the source directory in the recovery journal.
    #[serde(skip)]
    image_data: Option<Vec<u8>>,
}

impl Change {
    fn apply(mut self, dir: &Path) -> Result<()> {
        if let Some(id) = self.remove_history.as_deref()
            && (self.history.is_some() || !t3_chat::valid(id)
                || self.records.get(id).is_none_or(|row| {
                    row["deleted"] != true && !(owns_history(id, row) && row[OVERSIZED] == true)
                }))
        {
            return Err(failed());
        }
        if let Some((id, detail)) = &self.history {
            if !t3_chat::valid(id) || detail["id"] != *id || !detail["messages"].is_array() {
                return Err(failed());
            }
            save(&snapshot(dir, id), detail)?;
            if let Some(bytes) = &self.image_data
                && images::persist(dir, id, bytes).is_err()
                && let Some(row) = self.records.get_mut(id)
            {
                // An unavailable cache must not prevent text recovery.
                images::reconcile(dir, id, row);
            }
        }
        if let Some(id) = self.remove_history.as_deref() {
            storage::remove_if_present(&snapshot(dir, id)).map_err(|_| failed())?;
            images::persist(dir, id, &[]).map_err(|_| failed())?;
        }
        save(&dir.join(LINKS), &self.records)
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Intent {
    before: String,
    after: String,
    change: Change,
}

fn registry_digest(dir: &Path) -> Result<String> {
    // T3 conversations can be owned locally without any project registry.
    if !storage::regular_exists_no_follow(&dir.join("projects.json")).map_err(|_| failed())? {
        return Ok("absent".to_owned());
    }
    let bytes =
        storage::read(&dir.join("projects.json"), projects::STORE_LIMIT).map_err(|_| failed())?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn stage(dir: &Path, bytes: Option<&[u8]>, change: Change) -> Result<Intent> {
    let before = registry_digest(dir)?;
    // For a standalone deletion, publishing the marker commits the operation.
    // A restart then finishes both the tombstone and the snapshot removal.
    let after = bytes.map_or_else(|| before.clone(), |data| blake3::hash(data).to_hex().to_string());
    let intent = Intent { before, after, change };
    // A replay must fit each independent store, even when the intent fits.
    if serde_json::to_vec(&intent.change.records)
        .map_err(|_| failed())?
        .len()
        > MAX_BYTES
    {
        return Err(error(413, "thread_store_full"));
    }
    let data = serde_json::to_vec(&intent).map_err(|_| failed())?;
    if data.len() > INTENT_LIMIT {
        return Err(error(413, "thread_store_full"));
    }
    storage::atomic(&dir.join(APPOINTMENT), &data, None).map_err(|_| failed())?;
    Ok(intent)
}

fn settle(dir: &Path, intent: Intent, committed: bool) -> Result<()> {
    if committed {
        intent.change.apply(dir)?;
    }
    storage::remove_if_present(&dir.join(APPOINTMENT)).map_err(|_| failed())?;
    Ok(())
}

pub(super) fn recover_appointment(dir: &Path) -> Result<()> {
    let marker = dir.join(APPOINTMENT);
    if !storage::regular_exists_no_follow(&marker).map_err(|_| failed())? {
        return Ok(());
    }
    let raw = storage::read(&marker, INTENT_LIMIT).map_err(|_| failed())?;
    let mut intent: Intent = serde_json::from_slice(&raw).map_err(|_| failed())?;
    let actual = registry_digest(dir)?;
    if actual != intent.before && actual != intent.after {
        return Err(error(503, "project_appointment_pending"));
    }
    let committed = actual == intent.after;
    if committed && let Some((id, _)) = &intent.change.history
        && let Some(row) = intent.change.records.get_mut(id)
    {
        images::reconcile(dir, id, row);
    }
    settle(dir, intent, committed)
}

pub(super) fn commit_project(
    dir: &Path,
    bytes: &[u8],
    change: Option<Change>,
    write: impl FnOnce() -> std::io::Result<()>,
) -> Result<()> {
    let write_error = || error(500, "project_write_failed");
    let Some(change) = change else {
        return write().map_err(|_| write_error());
    };
    let intent = stage(dir, Some(bytes), change)?;
    if write().is_err() {
        // On some filesystems the replacement can precede a failed sync.
        recover_appointment(dir)?;
        return Err(write_error());
    }
    settle(dir, intent, true)
}

pub(super) fn forget_project(dir: &Path, project: &str) -> Result<()> {
    let mut records = links(dir)?;
    let mut changed = false;
    for row in records.values_mut() {
        if row["project_id"] == project
            && let Some(fields) = row.as_object_mut()
        {
            fields.remove("project_id");
            changed = true;
        }
    }
    if changed {
        save(&dir.join(LINKS), &records)?;
    }
    Ok(())
}

fn clear_t3(dir: &Path, project: &Value) -> Result<Option<Change>> {
    if let Some(previous) = previous_t3(project) {
        let mut records = links(dir)?;
        if release(&mut records, previous, project) {
            return Ok(Some(Change {
                records,
                history: None,
                remove_history: None,
                image_data: None,
            }));
        }
    }
    Ok(None)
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
    let (result, change) = prepare(dir, live, id, patch, project)?;
    change.apply(dir)?;
    Ok(result)
}

fn prepare(
    dir: &Path,
    live: Option<&LiveServices>,
    id: &str,
    patch: ThreadPatch,
    project: Option<&Value>,
) -> Result<(Value, Change)> {
    if patch.provider.is_some()
        || patch.model.is_some()
        || patch.permission_ceiling.is_some()
        || patch.effort.is_some()
    {
        return Err(error(400, "invalid_request"));
    }
    if !t3_chat::valid(id) {
        return Err(error(400, "invalid_id"));
    }
    let mut records = links(dir)?;
    if let Some(project) = project
        && let Some(previous) = previous_t3(project)
    {
        release(&mut records, previous, project);
    }
    let (mut history, mut remove_history) = (None, None);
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
        history = t3_chat::history::saved_detail(&db, id, MAX_BYTES)
            .map_err(|_| failed())?.map(|detail| (id.to_owned(), detail));
        // Only confirmed overflow invalidates a snapshot. Offline edits preserve it.
        if history.is_none() {
            remove_history = Some(id.to_owned());
            *row = images::public_row(row);
            row[OVERSIZED] = json!(true);
        } else if let Some(fields) = row.as_object_mut() {
            fields.remove(OVERSIZED);
        }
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
    let image_data = history.as_ref().and_then(|(_, detail)| {
        images::prepare(dir, id, row, detail, live.and_then(|l| l.bridge_userdata.as_deref()))
    });
    let mut result = images::public_row(row);
    result["id"] = json!(format!("t3:{id}"));
    if result["title"].is_null() {
        result["title"] = result["original_title"].clone()
    }
    Ok((result, Change { records, history, remove_history, image_data }))
}

pub(super) fn appoint(
    dir: &Path,
    live: Option<&LiveServices>,
    svc: &SessionService,
    rows: &[Value],
    i: usize,
    value: &Value,
) -> Result<Option<Change>> {
    if value.is_null() {
        return clear_t3(dir, &rows[i]);
    }
    let invalid = || error(400, "invalid_orchestrator");
    let tid = value.as_str().ok_or_else(invalid)?;
    let project = rows[i]["id"].as_str().ok_or_else(invalid)?;
    if tid == crate::threads::MAIN_CONSOLE_THREAD_ID
        || rows.iter().enumerate().any(|(j, p)| {
            j != i && (p["orchestrator_thread_id"] == tid || p["mainThreadId"] == tid)
        })
    {
        return Err(invalid());
    }
    if let Some(id) = tid.strip_prefix("t3:") {
        let (_, change) = prepare(
            dir,
            live,
            id,
            ThreadPatch {
                archived: Some(false),
                ..Default::default()
            },
            Some(&rows[i]),
        )?;
        Ok(Some(change))
    } else {
        let thread = svc.get_thread(tid).map_err(|_| invalid())?;
        // The project write commits the appointment. ThreadStore resolves it
        // on read, so a failed PATCH cannot leave a second, partial binding.
        if thread.archived
            || crate::threads::is_main_console(&thread)
            || !matches!(
                thread.role.as_deref(),
                None | Some(crate::threads::PROJECT_FEED_ROLE)
            )
            || thread.project_id.as_deref().is_some_and(|p| p != project)
        {
            return Err(invalid());
        }
        clear_t3(dir, &rows[i])
    }
}

#[cfg(test)]
#[path = "appointment_recovery_tests.rs"]
mod appointment_recovery_tests;

#[cfg(test)]
#[path = "native_appointment_tests.rs"]
mod native_appointment_tests;

fn prepare_unlink(dir: &Path, tid: &str) -> Result<Option<Vec<u8>>> {
    let path = dir.join("projects.json");
    let mut rows = projects::read_projects(&path)?;
    let mut changed = false;
    for p in &mut rows {
        let before = p["threads"].as_array().map(Vec::len);
        if let Some(items) = p["threads"].as_array_mut() {
            items.retain(|t| project_counts::linked_id(t) != Some(tid))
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
    if !changed {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&rows).map_err(|_| failed())?;
    if bytes.len() > projects::STORE_LIMIT
        || rows
            .iter()
            .any(|row| row.to_string().len() > projects::LIMIT)
    {
        return Err(error(413, "project_too_large"));
    }
    Ok(Some(bytes))
}

pub(crate) fn delete_native(svc: &SessionService, id: &str) -> Result<()> {
    delete_with(svc, id, |path, bytes| storage::atomic(path, bytes, None))
}

fn delete_with(
    svc: &SessionService,
    id: &str,
    write: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let dir = root(svc)?;
    let _guard = projects::lock_writer(&dir)?;
    let bytes = prepare_unlink(&dir, id)?;
    let store = svc.thread_store();
    let store = store.lock().map_err(|_| error(500, "thread_lock"))?;
    store
        .delete_with_unlink(id, bytes.is_some(), || match bytes {
            Some(bytes) => write(&dir.join("projects.json"), &bytes),
            None => Ok(()),
        })
        .map_err(|err| map_service_error(err.into()))
}

pub(super) fn archive_lock(svc: &SessionService) -> Result<fw_core::storage::SidecarLock> {
    projects::lock_writer(&root(svc)?)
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
                let change = Change {
                    records,
                    history: None,
                    remove_history: Some(id.to_owned()),
                    image_data: None,
                };
                if let Some(bytes) = prepare_unlink(&dir, &format!("t3:{id}"))? {
                    commit_project(&dir, &bytes, Some(change), || {
                        storage::atomic(&dir.join("projects.json"), &bytes, None)
                    })?;
                } else {
                    let intent = stage(&dir, None, change)?;
                    settle(&dir, intent, true)?;
                }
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

fn is_thread_detail(target: t3_chat::Target) -> bool {
    matches!(target, t3_chat::Target::Thread(raw) if !raw.contains('/'))
}

// Anchored pages and message expansions cannot establish the current tail.
fn recent_page(head: &Head, target: t3_chat::Target) -> Option<t3_chat::history::RecentPage> {
    if head.method != "GET" || !is_thread_detail(target) {
        return None;
    }
    t3_chat::history::RecentPage::parse(head.query.unwrap_or_default())
}

pub(crate) use images::visit_saved_uploads;

fn saved_history(dir: &Path, id: &str) -> Result<Value> {
    let bytes = storage::read(&snapshot(dir, id), MAX_BYTES).map_err(|_| failed())?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let messages = data["messages"].as_array().ok_or_else(failed)?;
    if data["id"] != id
        || messages
            .iter()
            .any(|row| !row.is_object() || row.get("thread_id").is_some_and(|thread| thread != id))
    {
        return Err(failed());
    }
    Ok(data)
}

// Keep only an index into each saved transcript. Losing a cursor just
// restarts a sweep. Never hold this mutex during SQLite or filesystem I/O.
fn prefix_matches(
    dir: &Path,
    id: &str,
    rows: &[Value],
    hidden: usize,
    live: Option<&LiveServices>,
) -> Result<bool> {
    use std::sync::Mutex;

    const MAX_SWEEPS: usize = 128;
    static SWEEPS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());
    let key = snapshot(dir, id);
    let previous = SWEEPS.lock().map_err(|_| failed())?.get(&key).copied();
    let end = previous.unwrap_or(hidden).min(hidden);
    let path = live.and_then(|l| l.bridge_userdata.as_deref()).ok_or_else(failed)?;
    let db = t3_chat::open(path).map_err(|_| failed())?;
    let next = t3_chat::history::check_saved_prefix(&db, id, rows, end).map_err(|_| failed())?;
    let mut sweeps = SWEEPS.lock().map_err(|_| failed())?;
    if let Some(start) = next.filter(|&start| start > 0) {
        if sweeps.len() >= MAX_SWEEPS && !sweeps.contains_key(&key) {
            sweeps.pop_first();
        }
        sweeps.insert(key, start);
    } else {
        sweeps.remove(&key);
    }
    Ok(next.is_some())
}

pub(super) fn saved_image(svc: &SessionService, id: &str) -> Option<t3_attachments::Image> {
    images::lookup(svc, id)
}

// Recheck ownership under the writer lock so a late bridge response
// cannot undo a concurrent delete.
fn refresh_history(
    dir: &Path,
    id: &str,
    data: &Value,
    page: &t3_chat::history::RecentPage,
    link: &Value,
    live: Option<&LiveServices>,
) -> Result<()> {
    let latest = data["messages"].as_array().ok_or_else(failed)?;
    if let Ok(saved) = saved_history(dir, id)
        && t3_chat::history::saved_tail_matches(&saved, data, page)
        && !images::needs_backfill(dir, id, link, &saved, live.and_then(|l| l.bridge_userdata.as_deref()))
    {
        let rows = saved["messages"].as_array().ok_or_else(failed)?;
        let hidden = rows.len() - latest.len();
        if hidden == 0 || prefix_matches(dir, id, rows, hidden, live)? {
            return Ok(());
        }
    }
    let _guard = projects::lock_writer(dir)?;
    if links(dir)?.get(id).is_none_or(|row| row["deleted"] == true) {
        return Err(error(404, "thread_deleted"));
    }
    let (_, change) = prepare(dir, live, id, ThreadPatch::default(), None)?;
    if change.history.is_none() {
        if change.remove_history.is_some()
            && (link[OVERSIZED] != true || storage::regular_exists_no_follow(&snapshot(dir, id)).map_err(|_| failed())?)
        {
            change.apply(dir)?;
        }
        return Err(failed());
    }
    change.apply(dir)?;
    if !t3_chat::history::saved_tail_matches(&saved_history(dir, id)?, data, page) {
        return Err(failed());
    }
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

// own records the original title even when it is empty. A manual project
// reference alone does not establish ownership of a saved conversation.
fn owns_history(id: &str, link: &Value) -> bool {
    t3_chat::valid(id) && link["original_title"].is_string() && link["deleted"] != true
}

fn detached_rows(
    dir: &Path,
    records: &Links,
    rows: &mut Vec<Value>,
    db: Option<&rusqlite::Connection>,
) {
    // A live page may omit active threads on later pages. Only a failed
    // list request can use local history alone to determine membership.
    let sql = format!("SELECT 1{} AND t.thread_id=?1", t3_chat::ACTIVE);
    let mut active = match db.map(|db| db.prepare(&sql)).transpose() {
        Ok(statement) => statement,
        Err(_) => return,
    };
    for (id, link) in records {
        if !owns_history(id, link) || (db.is_some() && rows.iter().any(|t| t["id"] == *id)) {
            continue;
        }
        if let Some(stmt) = &mut active
            && !matches!(stmt.exists([id]), Ok(false))
        {
            continue;
        }
        if saved_history(dir, id).is_err() {
            continue;
        }
        let mut row = images::public_row(link);
        row["id"] = json!(id);
        row["source"] = json!("t3");
        row["detached"] = json!(true);
        crate::host_label::stamp(&mut row);
        row["status"] = json!("detached");
        if row["title"].is_null() {
            row["title"] = row["original_title"].clone()
        }
        rows.push(row);
    }
}

pub(super) fn bridge(
    svc: Option<&SessionService>,
    head: &Head,
    target: t3_chat::Target,
    live: Option<&LiveServices>,
    read: impl FnOnce() -> Response,
) -> Response {
    // Project plain JSON first. Early compression breaks local overlays, and an
    // early 304 skips snapshot refresh and can retain deleted child links.
    let response = project_bridge(svc, head, target, live, read);
    if matches!(head.method, "GET" | "HEAD") && is_thread_detail(target) && response.status == 200 {
        return tagged_json(head, crate::host_label::stamp_body(response.body), "no-store");
    }
    response
}

fn current_links(dir: &Path, id: Option<&str>) -> Result<Links> {
    let records = links(dir)?;
    if id.and_then(|id| records.get(id)).is_some_and(|r| r["deleted"] == true) {
        return Err(error(404, "thread_deleted"));
    }
    Ok(records)
}

pub(crate) fn t3_thread_available(dir: &Path, id: &str) -> bool {
    current_links(dir, Some(id)).is_ok()
}

fn project_bridge(
    svc: Option<&SessionService>,
    head: &Head,
    target: t3_chat::Target,
    live: Option<&LiveServices>,
    read: impl FnOnce() -> Response,
) -> Response {
    let Some(svc) = svc else { return read() };
    let Ok(dir) = root(svc) else { return failed() };
    let id = if let t3_chat::Target::Thread(raw) = target {
        decode_query_component(raw.split('/').next().unwrap_or_default()).ok()
    } else {
        None
    };
    // Guard sends before delivery. For reads, resolve ownership after the
    // bridge returns so a delete during a slow read takes precedence.
    if head.method == "POST" {
        return match current_links(&dir, id.as_deref()) {
            Ok(_) => read(),
            Err(response) => response,
        };
    }
    let resp = read();
    let records = match current_links(&dir, id.as_deref()) {
        Ok(records) if records.is_empty() => return resp,
        Ok(records) => records,
        Err(response) => return response,
    };
    let owned = id
        .as_deref()
        .filter(|id| records.get(*id).is_some_and(|link| owns_history(id, link)));
    let recent = recent_page(head, target);
    let first_page = matches!(head.method, "GET" | "HEAD")
        && target == t3_chat::Target::Threads
        && matches!(head.query, None | Some("" | "offset=0"));
    if matches!(resp.status, 404 | 503) && head.method == "GET" && first_page {
        let mut rows = Vec::new();
        detached_rows(&dir, &records, &mut rows, None);
        if rows.is_empty() {
            return resp;
        }
        return json_response(
            200,
            &json!({"threads":rows,"next_offset":null,"detached":true}),
        );
    }
    if matches!(resp.status, 404 | 503)
        && head.method == "GET"
        && let Some(id) = owned
        && let Ok(mut data) = saved_history(&dir, id)
    {
        overlay(&mut data, &records);
        return t3_chat::history::saved_response(head, target, &resp, data).unwrap_or(resp);
    }
    if resp.status != 200 {
        return resp;
    }
    let Ok(mut data) = serde_json::from_slice::<Value>(&resp.body) else {
        return failed();
    };
    if let Some(page) = recent
        && let Some(id) = owned
        && data["id"] == id
        && data["messages"].is_array()
        && let Err(response) = refresh_history(&dir, id, &data, &page, &records[id], live)
    {
        if response.status == 404 {
            return response;
        }
        data["snapshot_status"] = json!("degraded");
    }
    overlay(&mut data, &records);
    if first_page
        && let Some(db) = live
            .and_then(|l| l.bridge_userdata.as_deref())
            .and_then(|p| t3_chat::open(p).ok())
        && let Some(rows) = data["threads"].as_array_mut()
    {
        detached_rows(&dir, &records, rows, Some(&db));
    }
    json_response(200, &data)
}

#[cfg(test)]
#[path = "thread_ownership_tests.rs"]
mod tests;

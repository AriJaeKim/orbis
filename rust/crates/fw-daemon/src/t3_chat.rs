//! Read T3's v2 projections. Writes go through the installed T3 client or its local MCP API.
use crate::harness_api::redact_secrets_only;
use crate::t3_pending::{Interaction, interaction};
use crate::{
    http::{Head, Response, error, json_response, parse_json_body_with_limit},
    live_routes::LiveServices,
    t3_integration::bridge,
};
use fw_core::storage::VerifiedDir;
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub(crate) mod cache;
mod cli;
pub(crate) mod context;
use cli::{client, run};
pub(crate) mod history;
mod journal;
pub(crate) use journal::pending_mailbox_keys;
mod mailbox_send;
#[cfg(test)]
use mailbox_send::mailbox_send_with;
pub(crate) use mailbox_send::{Request, SendOutcome, TargetState, mailbox_send, target_state, thread_provider};
mod mcp;
pub(crate) use mcp::close_sessions;
#[cfg(test)]
pub(crate) use mcp::CLOSED;
mod project;
pub(crate) use project::project_export;
mod stuck_turn_watchdog;
pub(crate) use stuck_turn_watchdog::StuckTurnWatchdog;
pub(crate) mod transfer;
pub(crate) mod ws;
pub(crate) use history::{Target, attachment_id};

pub(crate) const MAX_BODY: usize = 64 * 1024;
const MAX_TITLE_CHARS: i64 = 160;
const PAGE: usize = 100;
const RECENT_OUTPUTS_PER_THREAD: i64 = 6;
const OUTPUT_PREVIEW_CHARS: i64 = 1200;
const PREVIEW_CHARS: i64 = 180;
const MAX_ID_BYTES: usize = 256;
const CLI_TIMEOUT: Duration = Duration::from_secs(15);
const CLI_POLL: Duration = Duration::from_millis(40);
const RUNTIME_BYTES: usize = 8192;
pub(crate) const ACTIVE: &str = " FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
 WHERE t.archived_at IS NULL AND t.deleted_at IS NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL";

/// Minimum accepted integer epoch-millisecond timestamp (`1e11` ms, ~1973-03-03).
/// Rejects smaller integers (such as Unix seconds) fail-closed so seconds are
/// never misread as milliseconds.
const MIN_EPOCH_MS: i64 = 100_000_000_000;

fn parse_json_timestamp_ms(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return epoch_ms(n);
    }
    parse_str_timestamp_ms(val.as_str()?.trim())
}

fn parse_sql_timestamp_ms(val: &rusqlite::types::Value) -> Option<i64> {
    use rusqlite::types::Value as SqlValue;
    match val {
        SqlValue::Integer(n) => epoch_ms(*n),
        SqlValue::Text(s) => parse_str_timestamp_ms(s.trim()),
        _ => None,
    }
}

fn parse_str_timestamp_ms(raw: &str) -> Option<i64> {
    if raw.is_empty() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis())
        .or_else(|| raw.parse::<i64>().ok().and_then(epoch_ms))
}

fn epoch_ms(n: i64) -> Option<i64> {
    (n >= MIN_EPOCH_MS).then_some(n)
}

pub(crate) fn valid(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.contains("..")
        && id
            .replace("%3A", ":")
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":_-.".contains(&c))
}
mod connection {
    use super::*;

    /// No open transaction, so waiting between queries never holds back T3's WAL.
    pub(super) fn open(dir: &Path) -> rusqlite::Result<Connection> {
        let db =
        Connection::open_with_flags(dir.join("statev2.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(crate::sqlite_pool::MIN_BUSY_TIMEOUT)?;
        db.pragma_update(None, "trusted_schema", false)?;
        Ok(db)
    }
}
/// One snapshot for several queries. T3 cannot reset its WAL until it is dropped, so
/// drop it before any other work.
pub(crate) fn open(dir: &Path) -> rusqlite::Result<Connection> {
    let db = connection::open(dir)?;
    db.execute_batch("BEGIN")?;
    Ok(db)
}
mod binding;
pub(crate) use binding::thread_binding;

fn rows(db: &Connection, sql: &str, args: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    db.prepare(sql)?
        .query_map(args, |r| {
            let raw: String = r.get(0)?;
            serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)
        })?
        .collect()
}
pub(crate) fn inventory(live: Option<&LiveServices>) -> Option<Value> {
    let db = open(live?.bridge_userdata.as_deref()?).ok()?;
    let projects=rows(&db,
 "SELECT json_object('id',project_id,'title',substr(title,1,?1),'root',workspace_root,'source','t3') FROM projection_projects WHERE deleted_at IS NULL AND archived_at IS NULL ORDER BY title",
 [MAX_TITLE_CHARS],
 ).ok()?;
    let leases=rows(&db,
 "SELECT json_object('source','t3','thread_id',r.thread_id,'run_id',r.run_id,'status',r.status,'root',coalesce(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root))
 FROM orchestration_v2_projection_runs r LEFT JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id LEFT JOIN projection_projects p ON p.project_id=t.project_id WHERE r.completed_at IS NULL",
 [],
 ).ok()?;
    let count: i64 = db
        .query_row(&format!("SELECT count(*){ACTIVE}"), [], |r| r.get(0))
        .ok()?;
    // Keep open work ahead of history, restricted to the same visible parents as the thread list.
    let agents = rows(&db, &format!(
        "SELECT json_object('subagent_id',a.subagent_id,'child_thread_id',a.child_thread_id,
         'status',a.status,'updated_at',a.updated_at,'title',substr(json_extract(a.payload_json,'$.title'),1,?1),
         'remote_host',substr(json_extract(a.payload_json,'$.remoteChild.label'),1,?3),
         'remote_environment_id',substr(json_extract(a.payload_json,'$.remoteChild.environmentId'),1,?3))
         FROM orchestration_v2_projection_subagents a
         WHERE a.thread_id IN (SELECT t.thread_id{ACTIVE})
         ORDER BY a.completed_at IS NULL DESC,a.updated_at DESC LIMIT ?2"
    ), [MAX_TITLE_CHARS + REDACTION_LOOKAHEAD, PAGE as i64, history::REMOTE_HOST_CHARS]).ok().map(|mut rows| {
        for row in &mut rows {
            redact_field(&mut row["title"], MAX_TITLE_CHARS);
            history::stamp_subagent_host(row);
        }
        rows
    });
    Some(json!({"projects":projects,"leases":leases,"thread_count":count,"subagents":agents}))
}
// Read past the display boundary so a split token still has its identifying suffix.
const REDACTION_LOOKAHEAD: i64 = 128;
fn redacted_preview(text: &str, limit: i64) -> String {
    redact_secrets_only(text).chars().take(limit as usize).collect()
}

fn redact_field(field: &mut Value, limit: i64) {
    if let Some(text) = field.as_str() {
        *field = Value::String(redacted_preview(text, limit));
    }
}

mod children;
pub(crate) use children::recent_children;

#[cfg(test)]
fn list(db: &Connection, offset: u32) -> rusqlite::Result<Value> {
    list_page(db, &history::ListPage { offset, ..Default::default() })
}

fn list_page(db: &Connection, page: &history::ListPage) -> rusqlite::Result<Value> {
    // Match history::attachment_id before LIMIT so invalid images cannot crowd out
    // older replies. Bound the intermediate JSON to history's 16 images per message.
    let valid_images = "SELECT value AS item, json_extract(value,'$.id') AS image_id
        FROM json_each(payload_json,'$.attachments')
        WHERE type='object' AND json_extract(value,'$.type')='image'
          AND json_type(value,'$.id')='text' AND length(image_id) BETWEEN 1 AND 256
          AND image_id GLOB '[A-Za-z0-9]*' AND image_id NOT GLOB '*[^A-Za-z0-9_-]*'
          AND instr(image_id,char(0))=0";
    let images = format!(
        "CASE WHEN json_type(payload_json,'$.attachments')='array' THEN (
        SELECT json_group_array(json_object(
          'type','image','id',image_id,
          'name',CASE WHEN json_type(item,'$.name')='text'
            AND json_extract(item,'$.name') NOT GLOB '*[/:\\]*'
            THEN substr(json_extract(item,'$.name'),1,?4) END,
          'mimeType',substr(json_extract(item,'$.mimeType'),1,32),
          'sizeBytes',CASE WHEN json_type(item,'$.sizeBytes')='integer'
            THEN json_extract(item,'$.sizeBytes') END))
        FROM ({valid_images} LIMIT 16)) END"
    );
    let sql = format!(
        "SELECT json_object(\
         'source','t3','id',t.thread_id,'title',substr(t.title,1,?4),\
         'parent_thread_id',json_extract(t.payload_json,'$.lineage.parentThreadId'),\
         'project',substr(p.title,1,?4),'project_id',p.project_id,\
         'status',coalesce((SELECT status FROM orchestration_v2_projection_runs \
           WHERE thread_id=t.thread_id ORDER BY ordinal DESC LIMIT 1),'idle'),\
         'model',json_extract(t.payload_json,'$.modelSelection.model'),\
         'updated_at',t.updated_at,\
         'subagents_count',(SELECT count(*) FROM orchestration_v2_projection_subagents \
           WHERE thread_id=t.thread_id AND completed_at IS NULL),\
         'preview',(SELECT substr(json_extract(payload_json,'$.text'),1,?1) \
           FROM orchestration_v2_projection_messages \
           WHERE thread_id=t.thread_id ORDER BY created_at DESC,message_id DESC LIMIT 1),\
         'recent_outputs',json(coalesce((\
           SELECT json_group_array(json_object(\
             'id',message_id,'text',text,'created_at',created_at,'streaming',streaming,\
             'images',images || '','link_row',link_row)) \
           FROM (SELECT message_id,coalesce(substr(json_extract(payload_json,'$.text'),1,?5),'') AS text,\
             CASE WHEN instr(json_extract(payload_json,'$.text'),'](')>0 THEN rowid END AS link_row,\
             created_at,coalesce(json_extract(payload_json,'$.streaming'),0) AS streaming,\
             {images} AS images \
             FROM orchestration_v2_projection_messages \
             WHERE thread_id=t.thread_id AND role='assistant' \
               AND (trim(coalesce(json_extract(payload_json,'$.text'),''),char(9,10,13,32))<>'' \
                 OR (json_type(payload_json,'$.attachments')='array' AND EXISTS ({valid_images}))) \
             ORDER BY created_at DESC,message_id DESC LIMIT ?6)),'[]'))) \
         {ACTIVE} ORDER BY t.updated_at DESC,t.thread_id LIMIT ?2 OFFSET ?3"
    );
    let mut threads = rows(
        db,
        &sql,
        params![
            PREVIEW_CHARS + REDACTION_LOOKAHEAD,
            page.limit as i64 + 1,
            page.offset,
            MAX_TITLE_CHARS + REDACTION_LOOKAHEAD,
            OUTPUT_PREVIEW_CHARS + REDACTION_LOOKAHEAD,
            if page.summary { 0 } else { RECENT_OUTPUTS_PER_THREAD }
        ],
    )?;
    let next = (threads.len() > page.limit).then_some(u64::from(page.offset) + page.limit as u64);
    threads.truncate(page.limit);
    // The read transaction pins rowids. Keep full replies out of the page aggregate:
    // only fetch one at a time for selected Markdown rows beyond the SQL lookahead.
    let mut linked_text = db.prepare(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
         WHERE rowid=?1",
    )?;
    let ids: Vec<_> = threads.iter().filter_map(|t| t["id"].as_str()).collect();
    let bindings = binding::page_bindings(db, &ids)?;
    for thread in &mut threads {
        crate::host_label::stamp(thread);
        if let Some(id) = thread["id"].as_str()
            && let Some(Some((provider, model))) = bindings.get(id)
        {
            thread["provider"] = Value::String(provider.clone());
            thread["model"] = Value::String(model.clone());
        }
        redact_field(&mut thread["title"], MAX_TITLE_CHARS);
        redact_field(&mut thread["project"], MAX_TITLE_CHARS);
        redact_field(&mut thread["preview"], PREVIEW_CHARS);
        if let Some(outputs) = thread["recent_outputs"].as_array_mut() {
            for output in outputs {
                let link_row = output
                    .as_object_mut()
                    .and_then(|obj| obj.remove("link_row"));
                let raw = output.as_object_mut().and_then(|obj| obj.remove("images"));
                let images = history::image_attachments(raw.as_ref().and_then(Value::as_str));
                if !images.is_empty() {
                    output["attachments"] = Value::Array(images);
                }
                let Some(text) = output["text"].as_str() else {
                    continue;
                };
                let clean = redact_secrets_only(text);
                let preview: String = clean.chars().take(OUTPUT_PREVIEW_CHARS as usize).collect();
                if let Some(rowid) = link_row.and_then(|v| v.as_i64()) {
                    let sql_limit = (OUTPUT_PREVIEW_CHARS + REDACTION_LOOKAHEAD) as usize;
                    let clean = if text.chars().nth(sql_limit - 1).is_some() {
                        linked_text.query_row([rowid], |row| {
                            Ok(redact_secrets_only(&row.get::<_, String>(0)?))
                        })?
                    } else {
                        clean
                    };
                    history::add_image_refs(output, &clean, &preview);
                }
                output["text"] = Value::String(preview);
            }
        }
    }
    Ok(json!({"threads":threads,"next_offset":next}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    message: Option<String>,
    #[serde(default)]
    upload_ids: Vec<String>,
    project_id: Option<String>,
    thread_id: Option<String>,
    mode: Option<DeliveryMode>,
    client_request_id: Option<String>,
    #[serde(default)]
    retry_only: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeliveryMode {
    #[default]
    Auto,
    Queue,
    Steer,
}

#[derive(Clone, Copy)]
pub(crate) struct Delivery<'a> {
    port: u16,
    mode: DeliveryMode,
    request_id: Option<&'a str>,
    retry_only: bool,
    recheck: Option<&'a dyn Fn(bool) -> bool>,
    /// Set before a send falls back to `t3 thread send`, so `recheck` applies that path's rule.
    via_cli: Option<&'a std::cell::Cell<bool>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeliveryError {
    Unavailable,
    RuntimeChanged,
    Unconfirmed,
    Runtime,
    Interaction,
    NotSendable,
    /// ESTOP was engaged before anything was sent.
    Stopped,
}

impl From<std::io::Error> for DeliveryError {
    fn from(_: std::io::Error) -> Self {
        Self::Unconfirmed
    }
}

pub(crate) fn respond(
    deliver: impl FnOnce(&Path, &str, &str, Vec<u8>, Delivery<'_>) -> Result<Value, DeliveryError>,
    head: &Head<'_>,
    target: Target<'_>,
    live: Option<&LiveServices>,
    uploads: Option<&Path>,
    profiles: Option<&std::sync::Mutex<crate::threads::ThreadStore>>,
    export: impl FnOnce(&str) -> Result<project::Export, Response>,
) -> Response {
    let request = match history::Request::parse(target, head) {
        Ok(request) => request,
        Err(reason) => return error(400, reason),
    };
    let id = request.thread_id();
    let dir = live.and_then(|s| s.bridge_userdata.as_deref());
    let Some(service) = bridge(live).filter(|s| s.up) else {
        // T3 may be stopped for an update or a restore. Do not hold its database open.
        if let Some(dir) = dir { cache::forget(dir); }
        return error(503, "t3_offline");
    };
    let Some(dir) = dir else {
        return error(503, "t3_state_unavailable");
    };
    if head.method != "POST" {
        let snapshot = || active_db(open(dir), id);
        return cache::read(dir, target.cache_key(head.query), || match snapshot() {
            Ok(db) => request.read(&db).unwrap_or_else(|_| error(503, "t3_state_unavailable")),
            Err(response) => response,
        });
    }
    let db = match active_db(connection::open(dir), id) {
        Ok(db) => db,
        Err(response) => return response,
    };
    let state = live.and_then(|s| s.daemon_dir.as_deref());
    if let (Some(id), Some(root)) = (id, state) {
        match crate::t3_handoff::send_allowed(root, id) {
            Ok(true) => {}
            Ok(false) => return error(409, "t3_thread_transferred"),
            Err(_) => return error(503, "t3_store_unavailable"),
        }
    }
    let push: Push = match parse_json_body_with_limit(head.body, MAX_BODY) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if id.is_none() && (push.mode.is_some() || push.client_request_id.is_some()) {
        return error(400, "invalid_request");
    }
    let request_id = push.client_request_id.as_deref();
    if (push.retry_only && request_id.is_none())
        || request_id.is_some_and(|value| crate::threads::validate_id(value).is_err())
    {
        return error(400, "invalid_request_id");
    }
    let mode = push.mode.unwrap_or_default();
    let address = id.map(|v| format!("t3:{v}")).or_else(|| push.thread_id.clone());
    if push.upload_ids.len() > crate::web_host_routes::MAX_PROMPT_ATTACHMENTS {
        return error(400, "too_many_attachments");
    }
    let mut paths = Vec::new();
    for upload in &push.upload_ids {
        let Some(root) = uploads else {
            return error(503, "uploads_unavailable");
        };
        match crate::attachments_routes::resolve_upload_id(root, upload) {
            Ok(path) => paths.push(path),
            Err(response) => return response,
        }
    }
    let restricted_uploads = || paths.iter().any(|path| binding::restricted_upload(path));
    let ml_isolation = || state.map(crate::toggles::ml_isolation_enabled).unwrap_or_else(|| {
        profiles.is_none_or(|s| s.lock().ok().is_none_or(|g| crate::toggles::ml_isolation_enabled(g.state_dir())))
    });
    let (verb, target, input, clean_summary, source_ml) = match (id, push.project_id, push.message, push.thread_id) {
        (Some(id), None, Some(mut m), None)
            if !m.trim().is_empty() || !push.upload_ids.is_empty() =>
        {
            for path in &paths {
                if !m.is_empty() {
                    m.push('\n');
                }
                m.push_str(&format!("Attached file: {}", path.display()));
                if m.len() > MAX_BODY {
                    return error(413, "payload_too_large");
                }
            }
            ("send", id.to_owned(), m.into_bytes(), None, false)
        }
        (None, Some(project), message, source) if valid(&project) => {
            // The project-start contract has no attachments or pinned recipient.
            if ml_isolation() && restricted_uploads() { return error(409, "claude_ml_context_excluded"); }
            if !paths.is_empty() { return error(400, "invalid_request"); }
            let packet = match project::start(&db, &project, message, source, export) {
                Ok(packet) => packet,
                Err(response) => return response,
            };
            ("start", project, packet.bytes, packet.clean_summary, packet.source_ml)
        }
        _ => return error(400, "invalid_request"),
    };
    drop(db);
    let marked = source_ml || std::str::from_utf8(&input).map_or(true, |text| {
        crate::dispatch_eval::ml_isolation::packet_has_ml(text, clean_summary.as_deref())
    });
    let profile_excluded = || address.as_deref().is_some_and(|key| {
        profiles.is_none_or(|store| crate::wake_inbox::delivery_adapter::profile_excluded(store, key))
    });
    // A portable summary can omit the source thread's restricted history.
    let restricted_start = id.is_none() && (marked || profile_excluded());
    let allowed = |persist: bool| {
        let tainted = marked || restricted_start || restricted_uploads();
        let restricted = ml_isolation() && (tainted || profile_excluded());
        // Project starts use the CLI default and cannot pin a model.
        (!restricted || id.is_some_and(|t| thread_binding(dir, t, mode).is_some()))
            && (!tainted || id.is_some() || profiles.is_some())
            && (!persist || !tainted || id.is_none_or(|t| {
                profiles.is_some_and(|p| p.lock().is_ok_and(|s| s.reconcile_takeover(t, None, true).is_ok()))
            }))
    };
    if !allowed(false) {
        return error(409, "claude_ml_context_excluded");
    }
    // Only a confirmed owner may answer a T3 question. T3 holds a queued message until the
    // waiting turn ends. Any other message could be taken as the answer. `t3 thread send` has no
    // queue-only option and answers an open question, so it never runs while one is open.
    let refused = std::cell::Cell::new(None);
    let via_cli = std::cell::Cell::new(false);
    let eligible = || id.is_none_or(|thread| {
        refused.set(match connection::open(dir).and_then(|db| interaction(&db, thread)) {
            Ok(Interaction::None) => None,
            Ok(Interaction::Live) if mode == DeliveryMode::Queue && !via_cli.get() => None,
            Ok(_) => Some((409, "t3_interaction_required")),
            Err(_) => Some((503, "t3_state_unavailable")),
        });
        refused.get().is_none() && state.is_none_or(|root| sendable(root, thread))
    });
    let recheck = |persist| {
        refused.set(None);
        !state.is_some_and(crate::estop::active) && eligible() && allowed(persist)
    };
    let options = Delivery {
        port: service.port, mode, request_id, retry_only: push.retry_only,
        recheck: Some(&recheck), via_cli: Some(&via_cli),
    };
    if !local_runtime(dir, service.port) {
        return error(503, "t3_local_runtime_unavailable");
    }
    let response = journal::once(state, &target, input, options, |bytes| {
        if !recheck(false) {
            return Err(DeliveryError::NotSendable);
        }
        let receipt = deliver(dir, verb, &target, bytes, options)?;
        if restricted_start || (id.is_none() && profile_excluded()) {
            let created = started_thread(&receipt, &target)?;
            if !profiles.is_some_and(|p| p.lock().is_ok_and(|s|
                s.reconcile_takeover(created, None, true).is_ok()))
            {
                return Err(DeliveryError::Unconfirmed);
            }
        }
        Ok(receipt)
    });
    // T3's own commit already invalidates later reads. Also cover a lost reply.
    cache::forget(dir);
    match refused.get() {
        // The claim was released before anything was sent, so name the specific reason.
        Some((status, code)) if response.status == 409 => error(status, code),
        _ => response,
    }
}

fn active_db(db: rusqlite::Result<Connection>, id: Option<&str>) -> Result<Connection, Response> {
    let unavailable = || error(503, "t3_state_unavailable");
    let db = db.map_err(|_| unavailable())?;
    if let Some(id) = id
        && !db
            .prepare(&format!("SELECT 1{ACTIVE} AND t.thread_id=?1"))
            .and_then(|mut stmt| stmt.exists([id]))
            .map_err(|_| unavailable())?
    {
        return Err(error(404, "t3_thread_not_found"));
    }
    Ok(db)
}

// Re-read local ownership and drain state at each transport boundary.
pub(crate) fn sendable(root: &Path, id: &str) -> bool {
    crate::http::t3_thread_available(root, id)
        && matches!(crate::t3_handoff::send_allowed(root, id), Ok(true))
}

pub(crate) fn active_question(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND completed_at IS NULL AND status='waiting')",
        [id],
        |row| row.get(0),
    )
}

fn local_runtime(dir: &Path, port: u16) -> bool {
    runtime_digest(dir, port).is_some()
}

/// Identifies one run of the local T3 server on this port. A restart rewrites the file.
pub(crate) fn runtime_digest(dir: &Path, port: u16) -> Option<blake3::Hash> {
    let bytes = VerifiedDir::strict(dir).ok()?.bounded_read("server-runtime.json", RUNTIME_BYTES).ok()?;
    let runtime: Value = serde_json::from_slice(&bytes).ok()?;
    (runtime["port"] == port && runtime["origin"] == format!("http://127.0.0.1:{port}"))
        .then(|| blake3::hash(&bytes))
}

pub(crate) fn deliver(
    dir: &Path, verb: &str, target: &str, input: Vec<u8>, options: Delivery<'_>,
) -> Result<Value, DeliveryError> {
    deliver_with(verb, target, input, options, |message| mcp::send(dir, target, message, options), || {
        if !local_runtime(dir, options.port) { return Err(DeliveryError::RuntimeChanged); }
        let mut cmd = client(dir).map_err(|_| DeliveryError::Unavailable)?;
        cmd.args(["thread", verb, target, "-", "--json"]);
        Ok(cmd)
    }, |mut cmd, input| run(&mut cmd, input, options.recheck))
}

fn deliver_with<C>(
    verb: &str, target: &str, input: Vec<u8>, options: Delivery<'_>,
    send: impl FnOnce(&str) -> Result<Value, DeliveryError>,
    prepare: impl FnOnce() -> Result<C, DeliveryError>,
    cli: impl FnOnce(C, Vec<u8>) -> Result<Vec<u8>, DeliveryError>,
) -> Result<Value, DeliveryError> {
    if verb == "send" {
        match send(std::str::from_utf8(&input).map_err(std::io::Error::other)?) {
            // T3's MCP tool refuses full-access threads before it submits anything, but its
            // command line can queue for them. Never downgrade a steer or retry an unclear send.
            Err(DeliveryError::Runtime) if options.mode != DeliveryMode::Steer => {}
            // A sender with no request ID cannot retry later. No tool call was sent.
            Err(DeliveryError::Unavailable)
                if options.mode == DeliveryMode::Auto && options.request_id.is_none() => {}
            result => return result,
        }
        if let Some(flag) = options.via_cli { flag.set(true); }
    }
    if options.recheck.is_some_and(|check| !check(false)) { return Err(DeliveryError::NotSendable); }
    let cmd = prepare()?;
    let stdout = cli(cmd, input)?;
    if verb == "send" { return mcp::cli_receipt(&stdout, target).ok_or(DeliveryError::Unconfirmed); }
    let data: Value = fw_core::json::parse_strict(&stdout, fw_core::json::Limits { max_bytes: MAX_BODY, max_depth: 16 }).map_err(|_| DeliveryError::Unconfirmed)?;
    let created = started_thread(&data, target)?;
    Ok(json!({"accepted":true, "source":"t3", "delivery":"accepted", "threadId":created}))
}

fn started_thread<'a>(data: &'a Value, target: &str) -> Result<&'a str, DeliveryError> {
    if data.get("accepted").is_some_and(|v| v != true)
        || data.get("ok").is_some_and(|v| v != true) || !data["error"].is_null()
        || (!data["projectId"].is_null() && data["projectId"] != target)
    {
        return Err(DeliveryError::Unconfirmed);
    }
    data["threadId"].as_str().filter(|t| valid(t) && !t.contains('%') && *t != target)
        .ok_or(DeliveryError::Unconfirmed)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod isolation_tests;
#[cfg(test)]
mod fallback_tests;

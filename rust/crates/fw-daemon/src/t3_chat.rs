//! Read T3's v2 projections. Writes go through the installed T3 client or its local MCP API.
use crate::harness_api::redact_secrets_only;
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

mod cli;
use cli::{client, run};
pub(crate) mod history;
mod journal;
pub(crate) use journal::pending_mailbox_keys;
mod mcp;
mod project;
pub(crate) use project::project_export;
pub(crate) mod transfer;
pub(crate) use history::{Target, attachment_id};

pub(crate) const MAX_BODY: usize = 64 * 1024;
const MAX_TITLE_CHARS: i64 = 160;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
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

pub(crate) fn valid(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.contains("..")
        && id
            .replace("%3A", ":")
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":_-.".contains(&c))
}
pub(crate) fn open(dir: &Path) -> rusqlite::Result<Connection> {
    let db =
        Connection::open_with_flags(dir.join("statev2.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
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
         'status',a.status,'updated_at',a.updated_at,'title',substr(json_extract(a.payload_json,'$.title'),1,?1))
         FROM orchestration_v2_projection_subagents a
         WHERE a.thread_id IN (SELECT t.thread_id{ACTIVE})
         ORDER BY a.completed_at IS NULL DESC,a.updated_at DESC LIMIT ?2"
    ), [MAX_TITLE_CHARS + REDACTION_LOOKAHEAD, PAGE as i64]).ok().map(|mut rows| {
        for row in &mut rows {
            redact_field(&mut row["title"], MAX_TITLE_CHARS);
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

fn list(db: &Connection, offset: u32) -> rusqlite::Result<Value> {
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
            PAGE as i64 + 1,
            offset,
            MAX_TITLE_CHARS + REDACTION_LOOKAHEAD,
            OUTPUT_PREVIEW_CHARS + REDACTION_LOOKAHEAD,
            RECENT_OUTPUTS_PER_THREAD
        ],
    )?;
    let next = (threads.len() > PAGE).then_some(u64::from(offset) + PAGE as u64);
    threads.truncate(PAGE);
    // The read transaction pins rowids. Keep full replies out of the page aggregate:
    // only fetch one at a time for selected Markdown rows beyond the SQL lookahead.
    let mut linked_text = db.prepare(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
         WHERE rowid=?1",
    )?;
    let mut binding_stmt = db.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
    )?;
    for thread in &mut threads {
        if let Some(id) = thread["id"].as_str()
            && let Ok(raw) = binding_stmt.query_row([id], |row| row.get::<_, String>(0))
            && let Some((provider, model)) = binding::binding(&raw)
        {
            thread["provider"] = Value::String(provider);
            thread["model"] = Value::String(model);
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
    waiting: bool,
    recheck: Option<&'a dyn Fn(bool) -> bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeliveryError {
    Unavailable,
    RuntimeChanged,
    Unconfirmed,
    Runtime,
    Interaction,
    NotSendable,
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
    let Some(service) = bridge(live).filter(|s| s.up) else {
        return error(503, "t3_offline");
    };
    let Some(dir) = live.and_then(|s| s.bridge_userdata.as_deref()) else {
        return error(503, "t3_state_unavailable");
    };
    let Ok(db) = open(dir) else {
        return error(503, "t3_state_unavailable");
    };
    if let Some(id) = id {
        match db
            .prepare(&format!("SELECT 1{ACTIVE} AND t.thread_id=?1"))
            .and_then(|mut stmt| stmt.exists([id]))
        {
            Ok(true) => {}
            Ok(false) => return error(404, "t3_thread_not_found"),
            Err(_) => return error(503, "t3_state_unavailable"),
        }
    }
    if head.method != "POST" {
        return request.read(&db).unwrap_or_else(|_| error(503, "t3_state_unavailable"));
    }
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
    // Preserve the installed CLI's question-answer behavior. A plain
    // t3_thread_send must not be mistaken for an answer to a pending question.
    // A newer queued turn does not supersede an active question. Never guess
    // whether the user's reply should answer a question after a failed read.
    let waiting = match id {
        Some(thread) => match active_question(&db, thread) {
            Ok(waiting) => waiting,
            Err(_) => return error(503, "t3_state_unavailable"),
        },
        None => false,
    };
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
    let (verb, target, input, clean_summary) = match (id, push.project_id, push.message, push.thread_id) {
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
            ("send", id.to_owned(), m.into_bytes(), None)
        }
        (None, Some(project), message, source) if valid(&project) => {
            // The project-start contract has no attachments or pinned recipient.
            if ml_isolation() && restricted_uploads() { return error(409, "claude_ml_context_excluded"); }
            if !paths.is_empty() { return error(400, "invalid_request"); }
            let packet = match project::start(&db, &project, message, source, export) {
                Ok(packet) => packet,
                Err(response) => return response,
            };
            ("start", project, packet.bytes, packet.clean_summary)
        }
        _ => return error(400, "invalid_request"),
    };
    drop(db);
    let marked = std::str::from_utf8(&input).map_or(true, |text| {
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
    let eligible = || {
        !(waiting && mode == DeliveryMode::Steer) && id.is_none_or(|thread| {
            (waiting || open(dir)
                .is_ok_and(|db| matches!(active_question(&db, thread), Ok(false))))
                && state.is_none_or(|root| sendable(root, thread))
        })
    };
    let recheck = |persist| eligible() && allowed(persist);
    let options = Delivery {
        port: service.port, mode, request_id, retry_only: push.retry_only, waiting,
        recheck: Some(&recheck),
    };
    if !local_runtime(dir, service.port) {
        return error(503, "t3_local_runtime_unavailable");
    }
    journal::once(state, &target, input, options, |bytes| {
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
    })
}

// Re-read local ownership and drain state at each transport boundary.
fn sendable(root: &Path, id: &str) -> bool {
    crate::http::t3_thread_available(root, id)
        && matches!(crate::t3_handoff::send_allowed(root, id), Ok(true))
}

pub(crate) fn mailbox_send(
    live: &LiveServices, id: &str, request_id: &str, input: Vec<u8>,
    mode: DeliveryMode, authorized: &dyn Fn(bool) -> bool,
) -> bool {
    mailbox_send_with(live, id, request_id, input, mode, authorized, deliver)
}

fn mailbox_send_with(
    live: &LiveServices, id: &str, request_id: &str, input: Vec<u8>,
    mode: DeliveryMode, authorized: &dyn Fn(bool) -> bool,
    deliver: impl FnOnce(&Path, &str, &str, Vec<u8>, Delivery<'_>) -> Result<Value, DeliveryError>,
) -> bool {
    let (Some(dir), Some(root)) = (live.bridge_userdata.as_deref(), live.daemon_dir.as_deref()) else { return false };
    let Some(service) = bridge(Some(live)).filter(|s| s.up) else { return false };
    let recheck = |persist| {
        valid(id) && sendable(root, id)
            && open(dir).is_ok_and(|db| {
                db.prepare(&format!("SELECT 1{ACTIVE} AND t.thread_id=?1"))
                    .and_then(|mut stmt| stmt.exists([id])).unwrap_or(false)
                    && matches!(active_question(&db, id), Ok(false))
            }) && authorized(persist)
    };
    let options = Delivery {
        port: service.port, mode, request_id: Some(request_id),
        retry_only: false, waiting: false, recheck: Some(&recheck),
    };
    journal::once(Some(root), id, input, options, |bytes| {
        if !local_runtime(dir, service.port) || !recheck(false) {
            return Err(DeliveryError::Unavailable);
        }
        deliver(dir, "send", id, bytes, options)
    }).status == 200
}

fn active_question(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND completed_at IS NULL AND status='waiting')",
        [id],
        |row| row.get(0),
    )
}

fn local_runtime(dir: &Path, port: u16) -> bool {
    let runtime = VerifiedDir::strict(dir)
        .ok()
        .and_then(|d| d.bounded_read("server-runtime.json", RUNTIME_BYTES).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    runtime.is_some_and(|r| r["port"] == port && r["origin"] == format!("http://127.0.0.1:{port}"))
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
    if options.waiting && options.mode == DeliveryMode::Steer {
        return Err(DeliveryError::NotSendable);
    }
    if verb == "send" && !(options.waiting && options.mode == DeliveryMode::Auto) {
        let message = std::str::from_utf8(&input).map_err(std::io::Error::other)?;
        match send(message) {
            Ok(receipt) => return Ok(receipt),
            // A structured runtime refusal precedes submission. Never downgrade
            // steer, answer a pending question for Queue, or retry an ambiguous call.
            Err(DeliveryError::Runtime) if options.mode != DeliveryMode::Steer && !options.waiting => {}
            // A legacy sender has no retry identity. Use the previous queue-only
            // path only if no tool call could have been sent. Never retry a send.
            Err(DeliveryError::Unavailable)
                if options.mode == DeliveryMode::Auto && options.request_id.is_none() => {}
            Err(failure) => return Err(failure),
        }
    }
    if options.recheck.is_some_and(|check| !check(false)) { return Err(DeliveryError::NotSendable); }
    let cmd = prepare()?;
    let stdout = cli(cmd, input)?;
    if verb == "send" {
        return mcp::cli_receipt(&stdout, target, options.waiting).ok_or(DeliveryError::Unconfirmed);
    }
    let data: Value = serde_json::from_slice(&stdout).map_err(|_| DeliveryError::Unconfirmed)?;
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
mod tests {
    use super::*;
    use crate::{
        http::parse_head,
        live_routes::{LocalServiceProber, LocalServiceStatus, ServiceProbeBackend},
        worktrees::tests::TempGitFixture,
    };
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::Arc,
    };
    struct Probe(u16);
    impl ServiceProbeBackend for Probe {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            LocalServiceProber::probe_ports(&[("t3_code", self.0)], Duration::from_secs(1))
        }
    }
    #[test]
    fn imported_identifiers_are_literal() {
        assert!(valid("import:task%3Aone.2"));
        assert!(!valid("a%2Fb"));
        assert!(!valid("a..b"));
    }

    #[test]
    fn projects_threads_messages_and_push_over_local_bridge() {
        let fix = TempGitFixture::new("t3-chat");
        let state = crate::storage::tests::TempDir::new("t3-chat-state");
        let profiles = std::sync::Mutex::new(crate::threads::ThreadStore::open(state.path()).unwrap());
        let dir = &fix.outside;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let mut live = LiveServices::new().with_service_prober(Arc::new(Probe(addr.port())));
        live.bridge_userdata = Some(dir.clone());
        live.daemon_dir = Some(state.path().to_owned());
        std::fs::write(
            dir.join("server-runtime.json"),
            json!({"port":addr.port(),"origin":format!("http://{addr}")}).to_string(),
        )
        .unwrap();
        let db = Connection::open(dir.join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
 CREATE TABLE projection_projects(project_id,title,workspace_root,deleted_at,archived_at);
 INSERT INTO projection_projects VALUES('p','Demo','root',NULL,NULL);
 CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
 INSERT INTO orchestration_v2_projection_threads VALUES('mcp:launch:1','Thread','p',1,'{"modelSelection":{"model":"model"}}',NULL,NULL);
 CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at);
 INSERT INTO orchestration_v2_projection_runs VALUES('run','mcp:launch:1','running',1,NULL);
 CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
 INSERT INTO orchestration_v2_projection_messages VALUES('msg','mcp:launch:1','user',1,'{"text":"hello"}');
 CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
 INSERT INTO orchestration_v2_projection_subagents VALUES('agent','mcp:launch:1','running',1,'{}','child',NULL);
 "#).unwrap();
        let status = inventory(Some(&live)).unwrap();
        assert_eq!(status["projects"][0]["title"], "Demo");
        assert_eq!(status["leases"][0]["run_id"], "run");
        assert_eq!(status["thread_count"], 1);
        assert_eq!(status["subagents"][0]["child_thread_id"], "child");
        assert_eq!(status["subagents"][0]["status"], "running");
        let read = |id| {
            let head = parse_head(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            respond(
                |_, _, _, _, _| panic!(),
                &head,
                id,
                Some(&live),
                None,
                Some(&profiles),
                |_| panic!(),
            )
        };
        let data = |id| serde_json::from_slice::<Value>(&read(id).body).unwrap();
        let id = Target::Thread("mcp:launch:1");
        let thread = &data(Target::Threads)["threads"][0];
        assert_eq!(thread["preview"], "hello");
        assert_eq!(thread["subagents_count"], 1);
        assert_eq!(thread["model"], "model");
        assert_eq!(data(id)["messages"][0]["content"], "hello");
        assert_eq!(data(id)["subagents"][0]["status"], "running");
        let title = "\u{754c}".repeat(MAX_TITLE_CHARS as usize);
        let long = format!("{title}x");
        for sql in [
            "UPDATE projection_projects SET title=?1",
            "UPDATE orchestration_v2_projection_threads SET title=?1",
            "UPDATE orchestration_v2_projection_subagents SET payload_json=json_object('title',?1)",
        ] {
            db.execute(sql, [&long]).unwrap();
        }
        assert_eq!(inventory(Some(&live)).unwrap()["projects"][0]["title"], title);
        let row = &data(Target::Threads)["threads"][0];
        assert_eq!(row["title"], title);
        assert_eq!(row["project"], title);
        assert_eq!(data(id)["subagents"][0]["title"], title);
        let mut unavailable = live.clone();
        unavailable.daemon_dir = Some(dir.join("statev2.sqlite"));
        let send = parse_head(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        let blocked = respond(
            |_, _, _, _, _| panic!(), &send, id, Some(&unavailable), None, None, |_| panic!(),
        );
        assert_eq!(blocked.status, 503);
        assert_eq!(serde_json::from_slice::<Value>(&blocked.body).unwrap()["error"]["code"], "t3_store_unavailable");
        // Stand in for the CLI transport. The production client owns T3 authentication.
        let mock = std::thread::spawn(move || {
            for expected in ["send/mcp:launch:1", "start/p"] {
                loop {
                    let (mut socket, _) = server.accept().unwrap();
                    let mut reader = BufReader::new(&socket);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        continue;
                    }
                    assert_eq!(line, format!("POST /{expected} HTTP/1.1\r\n"));
                    let mut body = String::new();
                    reader.read_to_string(&mut body).unwrap();
                    assert!(body.ends_with(if expected == "start/p" {
                        "packet"
                    } else {
                        "reply"
                    }));
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();
                    break;
                }
            }
        });
        let image = dir.join("att-photo.png");
        std::fs::write(&image, b"photo").unwrap();
        for (target, body, expected) in [
            (id, json!({"message":"follow up","mode":"steer","client_request_id":"ui-1","upload_ids":["att-photo.png"]}), 200),
            (id, json!({"message":"keep","mode":"queue","client_request_id":"ui-2"}), 503),
            (id, json!({"message":"wrong","mode":"restart"}), 400),
            (id, json!({"message":"wrong","client_request_id":"../bad"}), 400),
            (Target::Threads, json!({"project_id":"p","message":"new","mode":"steer"}), 400),
        ] {
            let body = body.to_string();
            let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",body.len());
            let head = parse_head(raw.as_bytes()).unwrap();
            let response = respond(
                |_, verb, thread, input, options| {
                    assert_eq!(verb, "send");
                    assert_eq!(thread, "mcp:launch:1");
                    if expected == 503 {
                        assert_eq!(options.mode, DeliveryMode::Queue);
                        assert_eq!(options.request_id, Some("ui-2"));
                        assert!(options.recheck.unwrap()(false));
                        let result = deliver_with(verb, thread, input, options, |_| {
                            db.execute("UPDATE orchestration_v2_projection_runs SET status='waiting'", []).unwrap();
                            Err(DeliveryError::Runtime)
                        }, || Ok(()), |(), _| panic!("queued text must not answer the question"));
                        assert_eq!(result, Err(DeliveryError::NotSendable));
                        db.execute("UPDATE orchestration_v2_projection_runs SET status='running'", []).unwrap();
                        return Err(DeliveryError::Unconfirmed);
                    }
                    assert_eq!(expected, 200);
                    assert_eq!(options.port, addr.port());
                    assert_eq!(options.mode, DeliveryMode::Steer);
                    assert_eq!(options.request_id, Some("ui-1"));
                    assert_eq!(input, format!("follow up\nAttached file: {}", image.display()).as_bytes());
                    Ok(json!({"accepted":true,"source":"t3","delivery":"steered"}))
                }, &head, target, Some(&live), Some(dir), Some(&profiles), |_| panic!(),
            );
            assert_eq!(response.status, expected);
            let receipt = serde_json::from_slice::<Value>(&response.body).unwrap();
            if expected == 200 {
                assert_eq!(receipt["delivery"], "steered");
            } else {
                assert_ne!(receipt["accepted"], true);
                assert!(!receipt.to_string().contains("fixture"));
            }
        }
        for (message, upload, status) in [
            ("", "att-photo.png", 200),
            ("Look", "att-photo.png", 200),
            ("Look", "../att-photo.png", 400),
            ("Look", "att-gone.png", 404),
        ] {
            let body = json!({"message":message,"upload_ids":[upload]}).to_string();
            let raw = format!(
                "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let response = respond(
                |_, verb, _, input, _| {
                    assert_eq!(status, 200);
                    assert_eq!(verb, "send");
                    let prefix = if message.is_empty() { "" } else { "Look\n" };
                    assert_eq!(
                        input,
                        format!("{prefix}Attached file: {}", image.display()).as_bytes()
                    );
                    Ok(json!({"accepted":true,"source":"t3"}))
                },
                &head,
                id,
                Some(&live),
                Some(dir),
                Some(&profiles),
                |_| panic!(),
            );
            assert_eq!(response.status, status);
        }
        for (target, body) in [
            (id, r#"{"message":"reply"}"#),
            (Target::Threads, r#"{"project_id":"p","thread_id":"local"}"#),
        ] {
            let raw = format!(
                "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let response = respond(
                |_, verb, target, input, options| {
                    assert_eq!(options.port, addr.port());
                    assert_eq!(options.mode, DeliveryMode::Auto);
                    let mut s = TcpStream::connect(addr)?;
                    s.set_read_timeout(Some(Duration::from_secs(2)))?;
                    write!(
                        s,
                        "POST /{verb}/{target} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n",
                        input.len()
                    )?;
                    s.write_all(&input)?;
                    s.shutdown(std::net::Shutdown::Write)?;
                    let mut reply = String::new();
                    s.read_to_string(&mut reply)?;
                    assert!(reply.starts_with("HTTP/1.1 200"));
                    Ok(json!({"accepted":true,"source":"t3"}))
                },
                &head,
                target,
                Some(&live),
                None,
                Some(&profiles),
                |source| {
                    assert_eq!(source, "local");
                    Ok(project::Export { bytes: b"packet".to_vec(), clean_summary: None })
                },
            );
            assert_eq!(response.status, 200);
        }
        mock.join().unwrap();
        let send = parse_head(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
        assert_eq!(
            respond(
                |_, _, _, _, _| panic!(),
                &send, id, Some(&live), None, Some(&profiles),
                |_| panic!()
            )
            .status,
            503
        );
        assert_eq!(read(Target::Threads).status, 503);
        assert_eq!(read(id).status, 503);
    }
}

#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod isolation_tests;
#[cfg(test)]
mod fallback_tests;

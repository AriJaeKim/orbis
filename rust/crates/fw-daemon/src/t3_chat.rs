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
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) mod history;
mod journal;
mod mcp;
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
    for thread in &mut threads {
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
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeliveryError {
    Unavailable,
    RuntimeChanged,
    Unconfirmed,
    Runtime,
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
    export: impl FnOnce(&str) -> Result<Vec<u8>, Response>,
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
        return request.read(&db, head).unwrap_or_else(|_| error(503, "t3_state_unavailable"));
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
    let options = Delivery {
        port: service.port, mode: push.mode.unwrap_or_default(),
        request_id, retry_only: push.retry_only, waiting,
    };
    let (verb, target, input) = match (id, push.project_id, push.message, push.thread_id) {
        (Some(id), None, Some(mut m), None)
            if !m.trim().is_empty() || !push.upload_ids.is_empty() =>
        {
            if push.upload_ids.len() > crate::web_host_routes::MAX_PROMPT_ATTACHMENTS {
                return error(400, "too_many_attachments");
            }
            for upload in push.upload_ids {
                let Some(root) = uploads else {
                    return error(503, "uploads_unavailable");
                };
                let path = match crate::attachments_routes::resolve_upload_id(root, &upload) {
                    Ok(path) => path,
                    Err(response) => return response,
                };
                if !m.is_empty() {
                    m.push('\n');
                }
                m.push_str(&format!("Attached file: {}", path.display()));
                if m.len() > MAX_BODY {
                    return error(413, "payload_too_large");
                }
            }
            ("send", id.to_owned(), m.into_bytes())
        }
        (None, Some(project), message, source) if valid(&project) && push.upload_ids.is_empty() => {
            let project_sql = "SELECT 1 FROM projection_projects
                WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL";
            match db
                .prepare(project_sql)
                .and_then(|mut stmt| stmt.exists([&project]))
            {
                Ok(true) => {}
                Ok(false) => return error(404, "t3_project_not_found"),
                Err(_) => return error(503, "t3_state_unavailable"),
            }
            let input = match (message, source) {
                (Some(m), None) if !m.trim().is_empty() => m.into_bytes(),
                (None, Some(source)) => match export(&source) {
                    Ok(packet) => packet,
                    Err(r) => return r,
                },
                _ => return error(400, "invalid_request"),
            };
            ("start", project, input)
        }
        _ => return error(400, "invalid_request"),
    };
    drop(db);
    if !local_runtime(dir, service.port) {
        return error(503, "t3_local_runtime_unavailable");
    }
    let state = live.and_then(|service| service.daemon_dir.as_deref());
    journal::once(state, &target, input, options, |bytes| {
        deliver(dir, verb, &target, bytes, options)
    })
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
    if options.waiting && options.mode == DeliveryMode::Steer {
        return Err(DeliveryError::NotSendable);
    }
    if verb == "send" && !(options.waiting && options.mode == DeliveryMode::Auto) {
        let message = std::str::from_utf8(&input).map_err(std::io::Error::other)?;
        match mcp::send(dir, target, message, options) {
            Ok(receipt) => return Ok(receipt),
            // A legacy sender has no retry identity. Use the previous queue-only
            // path only if no tool call could have been sent. Never retry a send.
            Err(DeliveryError::Unavailable)
                if options.mode == DeliveryMode::Auto && options.request_id.is_none() => {}
            Err(failure) => return Err(failure),
        }
    }
    let mut cmd = client(dir).map_err(|_| DeliveryError::Unavailable)?;
    cmd.args(["thread", verb, target, "-", "--json"]);
    run(&mut cmd, input)?;
    Ok(json!({"accepted":true, "source":"t3", "delivery":"accepted"}))
}

fn client(dir: &Path) -> std::io::Result<Command> {
    let home = dir
        .parent()
        .ok_or_else(|| std::io::Error::other("missing home"))?;
    #[cfg(windows)]
    // Invoke the desktop CLI entry point directly. A .cmd shim can expand
    // percent escapes in imported thread IDs and outlive a timed-out child.
    let mut cmd = {
        let install = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| std::io::Error::other("missing local app data"))?
            .join("Programs/t3code");
        let exe = ["T3 Code (Nightly).exe", "T3 Code.exe"]
            .map(|name| install.join(name))
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| std::io::Error::other("missing T3 client"))?;
        let mut client = Command::new(exe);
        client
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("T3CODE_DESKTOP_CLI_LAUNCHER", "1")
            .env("T3CODE_CLI_PATH", home.join("bin/t3.cmd"))
            .arg(install.join("resources/server.asar/apps/server/dist/bin.mjs"));
        client
    };
    #[cfg(not(windows))]
    let mut cmd = Command::new("t3");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.current_dir(home).env("T3CODE_HOME", home);
    Ok(cmd)
}
fn run(cmd: &mut Command, input: Vec<u8>) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || pipe.write_all(&input));
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return writer
                    .join()
                    .unwrap_or_else(|_| Err(std::io::Error::other("stdin failed")));
            }
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < CLI_TIMEOUT => std::thread::sleep(CLI_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    Err(std::io::Error::other("unconfirmed delivery"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn active_question_is_not_masked_by_queued_or_resolved_work() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        assert!(super::active_question(&db, "one").is_err());
        db.execute_batch("
            CREATE TABLE orchestration_v2_projection_runs(thread_id,ordinal,status,completed_at);
            INSERT INTO orchestration_v2_projection_runs VALUES
                ('one',1,'waiting',NULL), ('one',2,'queued',NULL),
                ('two',1,'waiting',123), ('three',1,'running',NULL);
        ").unwrap();
        assert!(super::active_question(&db, "one").unwrap());
        assert!(!super::active_question(&db, "two").unwrap());
        assert!(!super::active_question(&db, "three").unwrap());
    }

    use super::*;
    use crate::{
        http::parse_head,
        live_routes::{LocalServiceProber, LocalServiceStatus, ServiceProbeBackend},
        worktrees::tests::TempGitFixture,
    };
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, Read},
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
                        return Err(DeliveryError::Unconfirmed);
                    }
                    assert_eq!(expected, 200);
                    assert_eq!(options.port, addr.port());
                    assert_eq!(options.mode, DeliveryMode::Steer);
                    assert_eq!(options.request_id, Some("ui-1"));
                    assert_eq!(input, format!("follow up\nAttached file: {}", image.display()).as_bytes());
                    Ok(json!({"accepted":true,"source":"t3","delivery":"steered"}))
                }, &head, target, Some(&live), Some(dir), |_| panic!(),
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
                |source| {
                    assert_eq!(source, "local");
                    Ok(b"packet".to_vec())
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
                &send,
                id,
                Some(&live),
                None,
                |_| panic!()
            )
            .status,
            503
        );
        assert_eq!(read(Target::Threads).status, 503);
        assert_eq!(read(id).status, 503);
    }

    fn list_fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projection_projects(project_id,title,workspace_root,deleted_at,archived_at);
             INSERT INTO projection_projects VALUES('p','Demo','root',NULL,NULL);
             CREATE TABLE orchestration_v2_projection_threads(
               thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
             INSERT INTO orchestration_v2_projection_threads VALUES(
               'mcp:launch:2','Main','p','2026-12-14T21:56:37Z',
               '{\"modelSelection\":{\"model\":\"neon\"}}',NULL,NULL);
             CREATE TABLE orchestration_v2_projection_runs(
               run_id,thread_id,status,ordinal,completed_at);
             INSERT INTO orchestration_v2_projection_runs VALUES('r1','mcp:launch:2','running',1,NULL);
             CREATE TABLE orchestration_v2_projection_messages(
               message_id,thread_id,role,created_at,payload_json);
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm1','mcp:launch:2','user','2026-12-14T21:54:00Z','{\"text\":\"Status\"}');
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm2','mcp:launch:2','assistant','2026-12-14T21:54:40Z','{\"text\":\"Step 1 passed\"}');
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm_ws','mcp:launch:2','assistant','2026-12-14T21:55:00Z','{\"text\":\"\\t\\n  \"}');
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm_null','mcp:launch:2','assistant','2026-12-14T21:55:10Z',NULL);
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm3','mcp:launch:2','assistant','2026-12-14T21:55:47Z','{\"text\":\"Saved checkpoint\"}');
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm4','mcp:launch:2','assistant','2026-12-14T21:56:37Z','{\"text\":\"Restored\"}');
             INSERT INTO orchestration_v2_projection_messages VALUES(
               'm5','mcp:launch:2','user','2026-12-14T21:57:00Z','{\"text\":\"Follow up\"}');
             CREATE TABLE orchestration_v2_projection_subagents(
               subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);",
        )
        .unwrap();
        db
    }

    #[test]
    fn clipped_markdown_images_survive_all_three_preview_limits() {
        let db = list_fixture();
        let media = format!("{}?path=media%2Fplot.png", fw_contract::ROUTE_MEDIA_LOCAL);
        let t3 = history::attachment_path("photo-2");
        let first = format!("{}![plot]({media})", "界".repeat(1198));
        let text = format!("{first}{}[photo]({t3})", "x".repeat(32_768));
        db.execute(
            "UPDATE orchestration_v2_projection_messages SET payload_json=?1 WHERE message_id='m4'",
            [json!({"text":text,"attachments":[{"type":"image","id":"other"}]}).to_string()],
        )
        .unwrap();
        let listed = list(&db, 0).unwrap();
        let recent = &listed["threads"][0]["recent_outputs"][0];
        let outputs = history::outputs(&db, &Default::default(), None).unwrap();
        let output = &outputs["outputs"][0];
        assert_eq!(recent["text"], format!("{}![", "界".repeat(1198)));
        assert_eq!(recent["text"], output["preview"]);
        assert!(recent.get("link_row").is_none());
        for item in [recent, output] {
            assert_eq!(item["image_refs"], json!([media, t3]));
            assert_eq!(item["attachments"][0]["id"], "other");
        }
        let page = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
        let item = &page["messages"][5];
        assert_eq!(item["message_id"], "m4");
        assert_eq!(item["content"].as_str().unwrap().chars().count(), 32_768);
        assert_eq!(item["image_refs"], json!([t3]));
        assert_eq!(item["attachments"], recent["attachments"]);
    }

    #[test]
    fn list_counts_only_displayable_replies_and_bounds_image_metadata() {
        let db = list_fixture();
        let image = json!({"type":"image","id":"pic_1","name":"shot KEY=hiddenvalue.png",
            "mimeType":"image/png","sizeBytes":68,"url":"file:///private","path":"private"});
        let invalid = json!([null, "bad", {"type":"file","id":"doc"},
            {"type":"image","id":"../private"},{"type":"image","id":42},
            {"type":"image","id":"_bad"},{"type":"image","id":"x".repeat(257)}]);
        let mut batch = vec![json!({"type":"image","id":"../bad"}); 17];
        batch.extend((0..20).map(|i| json!({"type":"image","id":format!("img-{i}")})));
        for (id, role, payload) in [
            ("z", "user", json!({"attachments":[image]})),
            ("y", "assistant", json!({"attachments":invalid})),
            ("x", "assistant", json!({"attachments":{"nested":image}})),
            (
                "w",
                "assistant",
                json!({"attachments":[image],"streaming":true}),
            ),
            ("v", "assistant", json!({"text":" \t","attachments":batch})),
            (
                "u",
                "assistant",
                json!({"text":"caption KEY=hiddenvalue","attachments":[
                    {"type":"image","id":"img","name":"C:\\private\\x","mimeType":"private"},
                    {"type":"image","id":"pic","name":"/private/x"}]}),
            ),
            (
                "t",
                "assistant",
                json!({"text":"text only","attachments":invalid}),
            ),
        ] {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages
                 VALUES(?1,'mcp:launch:2',?2,'2026-12-15T00:00:00Z',?3)",
                params![id, role, payload.to_string()],
            )
            .unwrap();
        }
        let listed = list(&db, 0).unwrap();
        let outputs = listed["threads"][0]["recent_outputs"].as_array().unwrap();
        let ids: Vec<_> = outputs.iter().map(|o| o["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["w", "v", "u", "t", "m4", "m3"]);
        assert_eq!(outputs[0]["text"], "");
        assert_eq!(outputs[0]["streaming"], 1);
        let expected = history::image_attachments(Some(&json!([image]).to_string()));
        assert_eq!(outputs[0]["attachments"], Value::Array(expected));
        let images = outputs[1]["attachments"].as_array().unwrap();
        assert_eq!(images.len(), 16);
        assert_eq!(images[15]["url"], "/v1/integrations/t3/attachments/img-15");
        assert!(outputs[2]["text"].as_str().unwrap().starts_with("caption"));
        assert!(outputs[2]["attachments"][0]["name"].is_null());
        assert!(outputs[2]["attachments"][1]["name"].is_null());
        assert!(outputs[3..].iter().all(|o| o.get("attachments").is_none()));
        assert!(outputs.iter().all(|o| o.get("images").is_none()));
        assert!(!listed.to_string().contains("private"));
        assert!(!listed.to_string().contains("hiddenvalue"));
    }

    #[test]
    fn list_projects_intermediate_assistant_outputs_and_detail_includes_traces() {
        let db = list_fixture();
        // Fail-open when orchestration_v2_projection_turn_items does not exist.
        let det_no_table = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
        assert_eq!(det_no_table["traces"].as_array().unwrap().len(), 0);

        db.execute_batch(
            "CREATE TABLE orchestration_v2_projection_turn_items(
               turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json);
             INSERT INTO orchestration_v2_projection_turn_items VALUES(
               'ti1','mcp:launch:2',1,'reasoning','completed','2026-12-14T21:54:30Z',
               '{\"text\":\"Checking CI\"}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES(
               'ti2','mcp:launch:2',2,'command_execution','completed','2026-12-14T21:54:35Z',
               '{\"input\":\"gh pr checks 328\",\"title\":\"Ran command\"}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES(
               'ti3','mcp:launch:2',3,'dynamic_tool','completed','2026-12-14T21:54:38Z',
               '{\"input\":{\"path\":\"a\"},\"title\":\"Read index.html\",\"toolName\":\"Read\"}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES(
               'ti4','mcp:launch:2',4,'file_change','completed','2026-12-14T21:54:39Z',
               '{\"fileName\":\"web/index.html\",\"title\":\"Changed files\"}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES(
               'ti5','mcp:launch:2',5,'assistant_message','completed','2026-12-14T21:54:40Z',
               '{\"text\":\"Step 1 passed\"}');",
        )
        .unwrap();
        let listed = list(&db, 0).unwrap();
        let outputs = listed["threads"][0]["recent_outputs"].as_array().unwrap();
        let texts: Vec<&str> = outputs.iter().map(|v| v["text"].as_str().unwrap()).collect();
        assert_eq!(texts, vec!["Restored", "Saved checkpoint", "Step 1 passed"]);
        // Each output carries its own message time, not the thread's update time.
        let stamps: Vec<&str> = outputs.iter().map(|v| v["created_at"].as_str().unwrap()).collect();
        assert_eq!(
            stamps,
            vec!["2026-12-14T21:56:37Z", "2026-12-14T21:55:47Z", "2026-12-14T21:54:40Z"]
        );
        let paged = history::outputs(&db, &Default::default(), None).unwrap();
        let ms: Vec<i64> = paged["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["created_at_ms"].as_i64().unwrap())
            .collect();
        assert_eq!(ms, vec![1_797_285_397_000, 1_797_285_347_000, 1_797_285_280_000]);
        let det = history::detail(&db, "mcp:launch:2", &Default::default()).unwrap();
        assert_eq!(det["messages"].as_array().unwrap().len(), 7);
        let traces = det["traces"].as_array().unwrap();
        assert_eq!(traces.len(), 4);
        assert_eq!(traces[0]["summary"], "Checking CI");
        assert_eq!(traces[1]["summary"], "gh pr checks 328");
        assert_eq!(traces[2]["summary"], "Read index.html");
        assert_eq!(traces[3]["summary"], "web/index.html");
    }
}

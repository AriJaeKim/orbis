//! Read T3's v2 projections. Only the installed T3 client writes to its server.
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

pub(crate) const MAX_BODY: usize = 64 * 1024;
const MAX_TITLE_CHARS: i64 = 160;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const PAGE: usize = 100;
const RECENT: i64 = 50;
const RECENT_OUTPUTS_PER_THREAD: i64 = 6;
const OUTPUT_PREVIEW_CHARS: i64 = 1200;
const RECENT_TRACES: i64 = 30;
const TRACE_SUMMARY_CHARS: i64 = 240;
const MESSAGE_CHARS: i64 = 16_384;
const PREVIEW_CHARS: i64 = 180;
const MAX_ID_BYTES: usize = 256;
const CLI_TIMEOUT: Duration = Duration::from_secs(15);
const CLI_POLL: Duration = Duration::from_millis(40);
const RUNTIME_BYTES: usize = 8192;
const ACTIVE: &str = " FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
 WHERE t.archived_at IS NULL AND t.deleted_at IS NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL";

fn valid(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.contains("..")
        && id
            .replace("%3A", ":")
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":_-.".contains(&c))
}
fn open(dir: &Path) -> rusqlite::Result<Connection> {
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
    Some(json!({"projects":projects,"leases":leases,"thread_count":count}))
}
fn list(db: &Connection, offset: u32) -> rusqlite::Result<Value> {
    let sql = format!(
        "SELECT json_object(\
         'source','t3','id',t.thread_id,'title',substr(t.title,1,?4),\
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
             'id',message_id,'text',text,'created_at',created_at,'streaming',streaming)) \
           FROM (SELECT message_id,substr(json_extract(payload_json,'$.text'),1,?5) AS text,\
             created_at,coalesce(json_extract(payload_json,'$.streaming'),0) AS streaming \
             FROM orchestration_v2_projection_messages \
             WHERE thread_id=t.thread_id AND role='assistant' \
               AND trim(coalesce(json_extract(payload_json,'$.text'),''),char(9,10,13,32))<>'' \
             ORDER BY created_at DESC,message_id DESC LIMIT ?6)),'[]'))) \
         {ACTIVE} ORDER BY t.updated_at DESC,t.thread_id LIMIT ?2 OFFSET ?3"
    );
    let mut threads = rows(
        db,
        &sql,
        params![
            PREVIEW_CHARS,
            PAGE as i64 + 1,
            offset,
            MAX_TITLE_CHARS,
            OUTPUT_PREVIEW_CHARS,
            RECENT_OUTPUTS_PER_THREAD
        ],
    )?;
    let next = (threads.len() > PAGE).then_some(u64::from(offset) + PAGE as u64);
    threads.truncate(PAGE);
    Ok(json!({"threads":threads,"next_offset":next}))
}
fn detail(db: &Connection, id: &str) -> rusqlite::Result<Value> {
    let mut messages = rows(
        db,
        "SELECT json_object('role',role,'content',substr(json_extract(payload_json,'$.text'),1,?2),\
         'truncated',length(json_extract(payload_json,'$.text'))>?2,'created_at',created_at) \
         FROM orchestration_v2_projection_messages \
         WHERE thread_id=?1 ORDER BY created_at DESC,message_id DESC LIMIT ?3",
        params![id, MESSAGE_CHARS, RECENT],
    )?;
    messages.reverse();
    let agents = rows(
        db,
        "SELECT json_object('id',subagent_id,'title',substr(json_extract(payload_json,'$.title'),1,?3),\
         'status',status,'child_thread_id',child_thread_id) \
         FROM orchestration_v2_projection_subagents \
         WHERE thread_id=?1 AND completed_at IS NULL ORDER BY updated_at DESC LIMIT ?2",
        params![id, PAGE as i64, MAX_TITLE_CHARS],
    )?;
    let trace_sql = "SELECT json_object('id',turn_item_id,'type',type,'status',status,\
        'updated_at',updated_at,'summary',substr(\
        CASE type \
        WHEN 'command_execution' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.input')='text' \
            THEN json_extract(payload_json,'$.input') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        WHEN 'dynamic_tool' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.toolName')='text' \
            THEN json_extract(payload_json,'$.toolName') END,char(9,10,13,32)),''),type) \
        WHEN 'file_change' THEN coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.fileName')='text' \
            THEN json_extract(payload_json,'$.fileName') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        ELSE coalesce(\
          nullif(trim(CASE WHEN json_type(payload_json,'$.summary')='text' \
            THEN json_extract(payload_json,'$.summary') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.text')='text' \
            THEN json_extract(payload_json,'$.text') END,char(9,10,13,32)),''),\
          nullif(trim(CASE WHEN json_type(payload_json,'$.title')='text' \
            THEN json_extract(payload_json,'$.title') END,char(9,10,13,32)),''),type) \
        END,1,?2)) \
        FROM orchestration_v2_projection_turn_items \
        WHERE thread_id=?1 AND type IN \
          ('reasoning','command_execution','dynamic_tool','file_change','file_search','web_search') \
        ORDER BY ordinal DESC,turn_item_id DESC LIMIT ?3";
    let mut traces = rows(db, trace_sql, params![id, TRACE_SUMMARY_CHARS, RECENT_TRACES])
        .unwrap_or_default();
    traces.reverse();
    Ok(json!({"source":"t3","id":id,"messages":messages,"subagents":agents,"traces":traces}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    message: Option<String>,
    #[serde(default)]
    upload_ids: Vec<String>,
    project_id: Option<String>,
    thread_id: Option<String>,
}

pub(crate) fn respond(
    deliver: impl FnOnce(&Path, &str, &str, Vec<u8>) -> std::io::Result<()>,
    head: &Head<'_>,
    id: Option<&str>,
    live: Option<&LiveServices>,
    uploads: Option<&Path>,
    export: impl FnOnce(&str) -> Result<Vec<u8>, Response>,
) -> Response {
    if id.is_some_and(|s| !valid(s)) {
        return error(400, "invalid_id");
    }
    let offset = match head.query {
        None | Some("") => 0,
        Some(q) if id.is_none() && head.method != "POST" => match q
            .strip_prefix("offset=")
            .and_then(|s| s.parse::<u32>().ok())
        {
            Some(n) => n,
            None => return error(400, "invalid_query"),
        },
        _ => return error(400, "invalid_query"),
    };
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
        return match id.map_or_else(|| list(&db, offset), |id| detail(&db, id)) {
            Ok(v) => json_response(200, &v),
            Err(_) => error(503, "t3_state_unavailable"),
        };
    }
    let push: Push = match parse_json_body_with_limit(head.body, MAX_BODY) {
        Ok(p) => p,
        Err(r) => return r,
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
    match deliver(dir, verb, &target, input) {
        Ok(()) => json_response(200, &json!({"accepted":true,"source":"t3"})),
        Err(_) => error(503, "t3_delivery_unconfirmed"),
    }
}

fn local_runtime(dir: &Path, port: u16) -> bool {
    let runtime = VerifiedDir::strict(dir)
        .ok()
        .and_then(|d| d.bounded_read("server-runtime.json", RUNTIME_BYTES).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    runtime.is_some_and(|r| r["port"] == port && r["origin"] == format!("http://127.0.0.1:{port}"))
}

pub(crate) fn deliver(dir: &Path, verb: &str, target: &str, input: Vec<u8>) -> std::io::Result<()> {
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
    cmd.current_dir(home)
        .env("T3CODE_HOME", home)
        .args(["thread", verb, target, "-", "--json"]);
    run(&mut cmd, input)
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
        let dir = &fix.outside;
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = server.local_addr().unwrap();
        let mut live = LiveServices::new().with_service_prober(Arc::new(Probe(addr.port())));
        live.bridge_userdata = Some(dir.clone());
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
        let read = |id| {
            let head = parse_head(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            respond(
                |_, _, _, _| panic!(),
                &head,
                id,
                Some(&live),
                None,
                |_| panic!(),
            )
        };
        let data = |id| serde_json::from_slice::<Value>(&read(id).body).unwrap();
        let id = Some("mcp:launch:1");
        let thread = &data(None)["threads"][0];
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
        let row = &data(None)["threads"][0];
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
                |_, verb, _, input| {
                    assert_eq!(status, 200);
                    assert_eq!(verb, "send");
                    let prefix = if message.is_empty() { "" } else { "Look\n" };
                    assert_eq!(
                        input,
                        format!("{prefix}Attached file: {}", image.display()).as_bytes()
                    );
                    Ok(())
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
            (None, r#"{"project_id":"p","thread_id":"local"}"#),
        ] {
            let raw = format!(
                "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let response = respond(
                |_, verb, target, input| {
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
                    Ok(())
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
                |_, _, _, _| panic!(),
                &send,
                id,
                Some(&live),
                None,
                |_| panic!()
            )
            .status,
            503
        );
        assert_eq!(read(None).status, 503);
        assert_eq!(read(id).status, 503);
    }

    #[test]
    fn list_projects_intermediate_assistant_outputs_and_detail_includes_traces() {
        let fix = TempGitFixture::new("t3-outputs-traces");
        let dir = &fix.outside;
        let db = Connection::open(dir.join("statev2.sqlite")).unwrap();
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
        // Fail-open when orchestration_v2_projection_turn_items does not exist.
        let det_no_table = detail(&db, "mcp:launch:2").unwrap();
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
        let det = detail(&db, "mcp:launch:2").unwrap();
        assert_eq!(det["messages"].as_array().unwrap().len(), 7);
        let traces = det["traces"].as_array().unwrap();
        assert_eq!(traces.len(), 4);
        assert_eq!(traces[0]["summary"], "Checking CI");
        assert_eq!(traces[1]["summary"], "gh pr checks 328");
        assert_eq!(traces[2]["summary"], "Read index.html");
        assert_eq!(traces[3]["summary"], "web/index.html");
    }
}

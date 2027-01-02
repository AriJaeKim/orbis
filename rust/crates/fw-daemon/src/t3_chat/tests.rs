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
                           // T3 holds a queued message until the waiting turn ends.
                           assert!(options.recheck.unwrap()(false));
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
                   Ok(project::Export { bytes: b"packet".to_vec(), source_ml: false, clean_summary: None })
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

   #[test]
   fn remote_subagents_report_remote_host_and_local_fallback() {
       let dir = std::env::temp_dir().join(format!("fw-t3-remote-host-{}", std::process::id()));
       let _ = std::fs::remove_dir_all(&dir);
       std::fs::create_dir_all(&dir).unwrap();
       let db = Connection::open(dir.join("statev2.sqlite")).unwrap();
       db.execute_batch(r#"
CREATE TABLE projection_projects(project_id,title,workspace_root,deleted_at,archived_at);
INSERT INTO projection_projects VALUES('p','Orbis','root',NULL,NULL);
CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
INSERT INTO orchestration_v2_projection_threads VALUES('mcp:launch:1','Main','p',1,'{}',NULL,NULL);
CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at);
CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
INSERT INTO orchestration_v2_projection_subagents VALUES
  ('sub-remote','mcp:launch:1','running',3,'{"title":"AGY Burn (5PR)","remoteChild":{"label":"DESKTOP-5PR6M9A.tail.ts.net","environmentId":"env-5pr"}}','child-remote',NULL),
  ('sub-env-only','mcp:launch:1','running',2,'{"title":"Remote Env Only","remoteChild":{"environmentId":"env-only-99"}}','child-env',NULL),
  ('sub-local','mcp:launch:1','running',1,'{"title":"Local Worker"}','child-local',NULL);
"#).unwrap();
       let mut live = LiveServices::default();
       live.bridge_userdata = Some(dir.clone());

       let inv = inventory(Some(&live)).unwrap();
       let inv_agents = inv["subagents"].as_array().unwrap();
       let find = |rows: &[Value], key: &str, id: &str| {
           rows.iter().find(|r| r[key] == id).cloned().unwrap()
       };

       let remote = find(inv_agents, "subagent_id", "sub-remote");
       assert_eq!(remote["host_name"], "DESKTOP-5PR6M9A");
       assert_eq!(remote["target_node"], "DESKTOP-5PR6M9A");
       assert_eq!(remote["remote_host"], "DESKTOP-5PR6M9A");
       assert_eq!(remote["remote_environment_id"], "env-5pr");

       let env_only = find(inv_agents, "subagent_id", "sub-env-only");
       assert_eq!(env_only["remote_environment_id"], "env-only-99");
       assert!(env_only.get("host_name").is_none(), "remote env-only delegate must not stamp local parent host");

       let local_row = find(inv_agents, "subagent_id", "sub-local");
       assert_eq!(local_row.get("host_name").and_then(Value::as_str), crate::host_label::local());
       assert!(local_row.get("remote_host").is_none());

       let mut detail = json!({});
       let conn = open(&dir).unwrap();
       history::attach_subthreads_for_test(&conn, "mcp:launch:1", &mut detail).unwrap();
       let detail_agents = detail["subagents"].as_array().unwrap();
       let detail_remote = find(detail_agents, "id", "sub-remote");
       assert_eq!(detail_remote["host_name"], "DESKTOP-5PR6M9A");
       assert_eq!(detail_remote["target_node"], "DESKTOP-5PR6M9A");
       assert_eq!(detail_remote["remote_environment_id"], "env-5pr");

       let detail_env_only = find(detail_agents, "id", "sub-env-only");
       assert_eq!(detail_env_only["remote_environment_id"], "env-only-99");
       assert!(detail_env_only.get("host_name").is_none());

       let detail_local = find(detail_agents, "id", "sub-local");
       assert_eq!(detail_local.get("host_name").and_then(Value::as_str), crate::host_label::local());

       drop(conn);
       drop(db);
       let _ = std::fs::remove_dir_all(&dir);
   }

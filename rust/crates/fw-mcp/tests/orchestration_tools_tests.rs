//! Exercise the native tool registry and daemon HTTP contracts using synthetic state.

use fw_mcp::protocol::{McpServer, ServerConfig};
use fw_mcp::tools::{call_tool, list_tools, ToolOutput};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TOKEN: &str = "synthetic_orchestration_bearer_0123456789";
static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

struct SkillDir(PathBuf);

impl SkillDir {
    fn new() -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = root.join(format!("fw_mcp_orchestration_{}_{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("daemon")).unwrap();
        Self(path)
    }

    fn publish(&self, listener: &TcpListener) {
        let config = json!({"http_port":listener.local_addr().unwrap().port(),"token":TOKEN});
        fs::write(self.0.join("daemon/local-api.json"), config.to_string()).unwrap();
    }

    fn call(&self, name: &str, args: Value) -> ToolOutput {
        call_tool(name, args.as_object().unwrap(), &self.0, None, 0.0).unwrap()
    }
}

impl Drop for SkillDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Exchange {
    request: &'static str,
    body: Value,
    status: u16,
    response: Value,
}

fn exchange(request: &'static str, body: Value, status: u16, response: Value) -> Exchange {
    Exchange {
        request,
        body,
        status,
        response,
    }
}

fn spawn_daemon(steps: Vec<Exchange>) -> (SkillDir, JoinHandle<()>) {
    let skill = SkillDir::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    listener.set_nonblocking(true).unwrap();
    let worker = thread::spawn(move || {
        for step in steps {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("missing daemon request {}: {error}", step.request),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), format!("{} HTTP/1.1", step.request));
            let mut authorized = false;
            let mut content_length = 0;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Authorization: Bearer ") {
                    authorized = value.trim_end() == TOKEN;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            assert!(authorized);
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            let body = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            };
            assert_eq!(body, step.body);
            let response = step.response.to_string();
            write!(
                stream,
                "HTTP/1.1 {} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                step.status,
                response.len(),
                response
            )
            .unwrap();
        }
    });
    (skill, worker)
}

fn assert_ok(result: ToolOutput) -> Value {
    assert!(!result.is_error, "{}", result.payload);
    result.payload
}

fn thread_fixture() -> Value {
    json!({"id":"thread-1","provider":"test","model":"test-model","project_id":"sample.project","messages":[]})
}

#[test]
fn tools_are_listed_with_closed_schemas_and_mutation_annotations() {
    let skill = SkillDir::new();
    let tools = list_tools(&skill.0);
    for (name, read_only, destructive) in [
        ("orchestrator_capabilities", true, false),
        ("dispatch_evaluate", true, false),
        ("dispatch_t3", false, false),
        ("thread_list", true, false),
        ("thread_read", true, false),
        ("thread_launch", false, false),
        ("create_threads", false, false),
        ("thread_send", false, false),
        ("thread_interrupt", false, true),
        ("thread_organize", false, false),
        ("schedule_task", false, false),
        ("schedule_list", true, false),
        ("schedule_delete", false, true),
        ("schedule_notepad", false, true),
        ("backlog_claim", false, false),
        ("backlog_claim_next", false, false),
        ("backlog_heartbeat", false, false),
        ("backlog_release", false, false),
        ("backlog_complete", false, false),
        ("worktree_list", true, false),
        ("worktree_create", false, false),
        ("worktree_remove", false, true),
    ] {
        let matching: Vec<_> = tools.iter().filter(|t| t["name"] == name).collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0]["inputSchema"]["additionalProperties"], false);
        assert_eq!(matching[0]["annotations"]["readOnlyHint"], read_only);
        assert_eq!(matching[0]["annotations"]["destructiveHint"], destructive);
    }
}

#[test]
fn dispatch_t3_forwards_prepare_and_replay_without_launching_a_second_task() {
    let args = json!({"operation":"prepare","client_request_id":"r1","can_isolate":true,
        "task_kind":"fix","risk_level":"medium","prompt":"Adjust the palette"});
    let payload = json!({"operation":"prepare","client_request_id":"r1","can_isolate":true,
        "evaluation":{"task_kind":"fix","risk_level":"medium","prompt":"Adjust the palette"}});
    let plan = json!({"launch":true,"run_id":"t3-a","worktree":true});
    let replay = json!({"launch":false,"run_id":"t3-a","phase":"submitted"});
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/dispatch/t3", payload.clone(), 200, plan.clone()),
        exchange("POST /v1/dispatch/t3", payload, 200, replay.clone()),
    ]);
    assert_eq!(assert_ok(skill.call("dispatch_t3", args.clone())),plan);
    assert_eq!(assert_ok(skill.call("dispatch_t3", args)),replay);
    worker.join().unwrap();
}

#[test]
fn environment_link_posts_only_to_local_peers_and_drops_response_details() {
    let args = json!({"url":"https://worker.test","pairing_code":"a".repeat(32)});
    let mut body = args.clone();
    body["action"] = json!("link");
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/peers", body, 200, json!({"peers":["private"]})),
    ]);
    assert_eq!(assert_ok(skill.call("environment_link", args)), json!({"linked":true}));
    worker.join().unwrap();
}

#[test]
fn dispatch_preview_forwards_the_task_and_returns_the_daemon_plan() {
    let task = json!({"task_kind":"blind_review", "author_provider":"codex", "risk_level":"medium", "touched_paths":["src/read.rs"]});
    let plan = json!({"action":"delegate","model_family":"gemini","model_id":"gemini-4-neon","effort":"medium","eligible_fallbacks":[]});
    let (skill, worker) = spawn_daemon(vec![exchange("POST /v1/dispatch/evaluate", task.clone(), 200, plan.clone())]);
    assert_eq!(assert_ok(skill.call("dispatch_evaluate", task)), plan);
    worker.join().unwrap();
}

fn capability_requests(model: &str) -> Vec<Exchange> {
    vec![
        exchange(
            "GET /v1/providers",
            Value::Null,
            200,
            json!({"providers":{"providers":{
                "test":{"models":[model],"enabled":true,"base_url":"http://example.invalid","api_key":"synthetic",
                    "protocol":"test","capabilities":{"effort":["low","high"]}},
                "unreported":{"models":[]}
            }}}),
        ),
        exchange(
            "GET /v1/providers/auth",
            Value::Null,
            200,
            json!({"ok":true,"providers":{
                "test":{"authenticated":true,"status":"connected","endpoint":"http://example.invalid"}
            }}),
        ),
        exchange(
            "GET /v1/health",
            Value::Null,
            200,
            json!({"ok":true,"version":"1.2.3","environment":"staging"}),
        ),
    ]
}

fn spawn_daemon_unordered(steps: Vec<Exchange>) -> (SkillDir, JoinHandle<()>) {
    use std::sync::{Arc, Mutex};
    let skill = SkillDir::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    listener.set_nonblocking(true).unwrap();
    let count = steps.len();
    let remaining = Arc::new(Mutex::new(steps));
    let worker = thread::spawn(move || {
        let mut workers = Vec::new();
        for _ in 0..count {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("missing daemon request: {error}"),
                }
            };
            let remaining = Arc::clone(&remaining);
            workers.push(thread::spawn(move || {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let req = req_line.trim_end().strip_suffix(" HTTP/1.1").unwrap();
                let mut authorized = false;
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Authorization: Bearer ") {
                        authorized = value.trim_end() == TOKEN;
                    }
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        content_length = value.trim().parse().unwrap();
                    }
                }
                assert!(authorized);
                let mut body = vec![0; content_length];
                reader.read_exact(&mut body).unwrap();
                let body = if body.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&body).unwrap()
                };
                let step = {
                    let mut guard = remaining.lock().unwrap();
                    let pos = guard
                        .iter()
                        .position(|s| s.request == req)
                        .unwrap_or_else(|| panic!("unexpected daemon request {req}"));
                    guard.remove(pos)
                };
                assert_eq!(body, step.body);
                let response = step.response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    step.status,
                    response.len(),
                    response
                )
                .unwrap();
            }));
        }
        for handle in workers {
            handle.join().unwrap();
        }
        assert!(remaining.lock().unwrap().is_empty());
    });
    (skill, worker)
}

#[test]
fn capabilities_join_provider_models_and_auth_without_returning_endpoint_or_credentials() {
    let (skill, worker) = spawn_daemon_unordered(capability_requests("test-model"));
    let response = assert_ok(skill.call("orchestrator_capabilities", json!({})));
    assert_eq!(
        response["providers"]["test"]["models"],
        json!(["test-model"])
    );
    assert_eq!(response["providers"]["test"]["auth"]["authenticated"], true);
    assert!(response["providers"]["unreported"]["auth"].is_null());
    assert_eq!(response["daemon"]["version"], "1.2.3");
    assert!(response["supported_options"]["thread_launch"].is_object());
    assert_eq!(response["supported_options"]["create_threads"]["properties"]["threads"]["maxItems"], 20);
    assert_eq!(response["supported_options"]["thread_organize"]["properties"]["settled"]["type"], "boolean");
    assert!(response["supported_options"].get("mcp_server_update").is_none());
    assert!(!response.to_string().contains("example.invalid"));
    assert!(!response.to_string().contains("synthetic"));
    worker.join().unwrap();
}

#[test]
fn capabilities_summary_preserves_routing_data_and_both_mcp_representations() {
    let requests = (0..3).flat_map(|_| capability_requests("モデル")).collect();
    let (skill, worker) = spawn_daemon_unordered(requests);
    let name = "orchestrator_capabilities";
    let default = assert_ok(skill.call(name, json!({})));
    let full = assert_ok(skill.call(name, json!({"view":"full"})));
    assert_eq!(default, full);
    let mut config = ServerConfig::new(skill.0.clone());
    config.compact.dual_output = true;
    let mut server = McpServer::new(config);
    let frame = server.handle_value(json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":name, "arguments":{"view":"summary"}}
    })).unwrap();
    worker.join().unwrap();
    let result = &frame["result"];
    assert_eq!(result["isError"], false, "{frame}");
    let text = result["content"][0]["text"].as_str().unwrap();
    let summary = &result["structuredContent"];
    assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), summary);
    let names = ["create_threads", "thread_organize", "thread_launch", "thread_send",
                 "schedule_task", "worktree_create"];
    assert_eq!(summary["supported_tools"], json!(names));
    assert!(summary.get("supported_options").is_none());
    assert_eq!(full["supported_options"].as_object().unwrap().len(), names.len());
    for tool in names {
        assert!(full["supported_options"][tool]["properties"].is_object());
    }
    for key in ["providers", "auth_registry_ok", "daemon"] {
        assert_eq!(summary[key], full[key]);
    }
    assert_eq!(summary["providers"]["test"]["capabilities"]["effort"], json!(["low","high"]));
    let full_bytes = full.to_string().len();
    eprintln!("capabilities: full={full_bytes} B summary={} B", text.len());
    let bytes = fw_mcp::strict_json::encode_frame(&frame, 2_000).unwrap();
    eprintln!("summary wire: {} B", bytes.len());
    assert!(text.len() < full_bytes);
}

#[test]
fn summary_budget_counts_escaping_and_structured_content() {
    let (skill, worker) = spawn_daemon_unordered(capability_requests(&"x".repeat(700)));
    let mut config = ServerConfig::new(skill.0.clone());
    config.compact.dual_output = true;
    let frame = McpServer::new(config).handle_value(json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"tool_call","arguments":{"name":"orchestrator_capabilities",
            "arguments":{"view":"summary"}}}
    })).unwrap();
    worker.join().unwrap();
    assert_eq!(frame["result"]["isError"], true);
    assert_eq!(frame["result"]["structuredContent"]["reason"], "summary_too_large_use_full");
    fw_mcp::strict_json::encode_frame(&frame, 2_000).unwrap();
}

#[test]
fn oversized_summary_requests_full_instead_of_silently_losing_models() {
    let model = "界".repeat(700);
    let (skill, worker) = spawn_daemon_unordered(capability_requests(&model));
    let result = skill.call("orchestrator_capabilities", json!({"view":"summary"}));
    assert!(result.is_error);
    assert_eq!(result.payload["reason"], "summary_too_large_use_full");
    worker.join().unwrap();
}

#[test]
fn thread_tools_default_retries_oversized_message_as_preview() {
    let (skill, worker) = spawn_daemon(vec![
        exchange("GET /v1/threads/thread-1?max_bytes=12288&cursor=abcd", Value::Null,
            413, json!({"error":"thread_message_exceeds_page_limit"})),
        exchange("GET /v1/threads/thread-1?preview=1&cursor=abcd", Value::Null,
            200, json!({"preview":true,"older_cursor":"ef01"})),
    ]);
    let result = assert_ok(skill.call("thread_read", json!({"id":"thread-1","cursor":"abcd"})));
    assert_eq!(result["preview"], true);
    assert_eq!(result["older_cursor"], "ef01");
    worker.join().unwrap();
}

#[test]
fn thread_list_passes_filters_and_thread_read_returns_a_page() {
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "GET /v1/threads?project=sample.project&limit=2&archived=false",
            Value::Null,
            200,
            json!({"threads":[{"id":"thread-1"}]}),
        ),
        exchange(
            "GET /v1/threads/thread-1?max_bytes=512&cursor=abcd",
            Value::Null,
            200,
            json!({"thread":{"id":"thread-1","messages":[]},"older_cursor":"ef01","has_more":true}),
        ),
    ]);
    let list = skill.call(
        "thread_list",
        json!({"project":"sample.project","limit":2,"archived":false}),
    );
    assert_eq!(assert_ok(list)["threads"][0]["id"], "thread-1");
    let page = skill.call(
        "thread_read",
        json!({"id":"thread-1","max_bytes":512,"cursor":"abcd"}),
    );
    assert_eq!(assert_ok(page)["older_cursor"], "ef01");
    worker.join().unwrap();
}

#[test]
fn mcp_server_update_is_opt_in_for_registry_and_capabilities() {
    let (skill, worker) =
        spawn_daemon_unordered((0..2).flat_map(|_| capability_requests("test-model")).collect());
    assert!(!list_tools(&skill.0).iter().any(|t| t["name"] == "mcp_server_update"));
    fs::write(skill.0.join("config.json"), r#"{"mcp_manager":{"mcp_tool":true}}"#).unwrap();
    let descriptor = list_tools(&skill.0).into_iter().find(|t| t["name"] == "mcp_server_update").unwrap();
    let response = assert_ok(skill.call("orchestrator_capabilities", json!({})));
    assert_eq!(response["supported_options"]["mcp_server_update"], descriptor["inputSchema"]);
    let summary = assert_ok(skill.call("orchestrator_capabilities", json!({"view":"summary"})));
    assert_eq!(summary["supported_tools"][6], "mcp_server_update");
    worker.join().unwrap();
}

#[test]
fn create_threads_validates_all_items_before_connecting() {
    let skill = SkillDir::new();
    let row = json!({"title":"Example","provider":"test","model":"demo"});
    for args in [
        json!({"threads":[]}),
        json!({"threads":vec![row.clone(); 21]}),
        json!({"threads":[row, {"title":"Missing provider"}]}),
        json!({"threads":[row], "extra":true}),
        json!({"threads":[row, {"title":"X","provider":"test","model":"demo","effort":"high"}]}),
        json!({"threads":vec![json!({"id":"duplicate","title":"X","provider":"test","model":"demo"}); 2]}),
    ] {
        assert!(call_tool("create_threads", args.as_object().unwrap(), &skill.0, None, 0.0).is_err());
    }
}

#[test]
fn create_threads_reports_partial_failure_at_batch_limit() {
    let row = json!({"title":"Example","provider":"test","model":"demo"});
    let steps = (0..20).map(|i| {
        let status = if i == 3 { 409 } else { 201 };
        exchange("POST /v1/threads", row.clone(), status, json!({"thread":{"id":format!("thread-{i}")}}))
    }).collect();
    let (skill, worker) = spawn_daemon(steps);
    let result = assert_ok(skill.call("create_threads", json!({"threads":vec![row; 20]})));
    worker.join().unwrap();
    assert_eq!(result["ok"], false);
    let rows = result["results"].as_array().unwrap();
    assert_eq!(rows.len(), 20);
    assert_eq!(rows.iter().filter(|r| r["ok"] == true && r["thread_id"].is_string()).count(), 19);
    assert_eq!(rows.iter().filter(|r| r["http_status"] == 409).count(), 1);
}

#[test]
fn create_threads_preserves_id_on_prompt_failure() {
    let row = json!({"title":"Example","provider":"test","model":"demo"});
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/threads", row.clone(), 201, json!({"thread":thread_fixture()})),
        exchange("POST /v1/prompt", json!({"thread_id":"thread-1","prompt":"Go","record_in_thread":true}), 503, json!({})),
    ]);
    let mut item = row;
    item["prompt"] = json!("Go");
    let result = assert_ok(skill.call("create_threads", json!({"threads":[item]})));
    worker.join().unwrap();
    assert_eq!(result["results"][0]["thread_id"], "thread-1");
    assert_eq!(result["results"][0]["stage"], "dispatch");
}

#[test]
fn thread_launch_without_prompt_only_creates_the_thread() {
    let create = json!({"title":"Example","provider":"test","model":"test-model","project_id":"sample.project"});
    let (skill, worker) = spawn_daemon(vec![exchange(
        "POST /v1/threads",
        create.clone(),
        201,
        json!({"thread":thread_fixture()}),
    )]);
    let result = assert_ok(skill.call("thread_launch", create));
    assert_eq!(result["thread"]["id"], "thread-1");
    assert!(result.get("dispatch").is_none());
    worker.join().unwrap();
}

#[test]
fn thread_launch_dispatches_a_recorded_prompt() {
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "POST /v1/threads",
            json!({"title":"Example","provider":"test","model":"test-model"}),
            201,
            json!({"thread":thread_fixture()}),
        ),
        exchange(
            "POST /v1/prompt",
            json!({"thread_id":"thread-1","prompt":"Hello","record_in_thread":true,"effort":"high"}),
            200,
            json!({"ok":true,"reply":"World","thread_id":"thread-1"}),
        ),
    ]);
    let result = skill.call(
        "thread_launch",
        json!({"title":"Example","provider":"test","model":"test-model",
        "prompt":"Hello","effort":"high"}),
    );
    assert_eq!(assert_ok(result)["dispatch"]["reply"], "World");
    worker.join().unwrap();
}

#[test]
fn thread_send_dispatches_a_recorded_prompt_to_the_existing_thread() {
    let (skill, worker) = spawn_daemon(vec![exchange(
        "POST /v1/prompt",
        json!({"thread_id":"thread-1","prompt":"Continue","record_in_thread":true}),
        200,
        json!({"ok":true,"reply":"Answer","thread_id":"thread-1"}),
    )]);
    let result = skill.call("thread_send", json!({"id":"thread-1","prompt":"Continue"}));
    assert_eq!(assert_ok(result)["thread_id"], "thread-1");
    worker.join().unwrap();
}

#[test]
fn launch_failure_returns_created_id_for_follow_up() {
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "POST /v1/threads",
            json!({"title":"Example","provider":"test","model":"test-model"}),
            201,
            json!({"thread":thread_fixture()}),
        ),
        exchange(
            "POST /v1/prompt",
            json!({"thread_id":"thread-1","prompt":"Hello","record_in_thread":true}),
            503,
            json!({"error":{"message":TOKEN}}),
        ),
    ]);
    let result = skill.call(
        "thread_launch",
        json!({"title":"Example","provider":"test","model":"test-model","prompt":"Hello"}),
    );
    assert!(result.is_error);
    assert_eq!(result.payload["thread"]["id"], "thread-1");
    assert_eq!(result.payload["stage"], "dispatch");
    assert_eq!(result.payload["http_status"], 503);
    assert!(!result.payload.to_string().contains(TOKEN));
    worker.join().unwrap();
}

#[test]
fn thread_interrupt_and_organize_preserve_daemon_contract() {
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "POST /v1/threads/thread-1/interrupt",
            Value::Null,
            202,
            json!({"thread_id":"thread-1","interrupt_requested":true}),
        ),
        exchange(
            "PATCH /v1/threads/thread-1",
            json!({"title":"Renamed","archived":false,"pinned":true,"settled":true}),
            200,
            json!({"thread":{"id":"thread-1","title":"Renamed","archived":false,"pinned":true,"settled":true}}),
        ),
    ]);
    let interrupted = skill.call("thread_interrupt", json!({"id":"thread-1"}));
    assert_eq!(assert_ok(interrupted)["interrupt_requested"], true);
    let organized = skill.call(
        "thread_organize",
        json!({"id":"thread-1","title":"Renamed","archived":false,"pinned":true,"settled":true}),
    );
    let result = assert_ok(organized);
    assert_eq!(result["thread"]["title"], "Renamed");
    assert_eq!(result["thread"]["settled"], true);
    worker.join().unwrap();
}

#[test]
fn schedule_compute_creation_replacement_and_clear() {
    let context = json!({"phase":"audit","author_provider":"claude","blind_review":true});
    let route = "PATCH /v1/schedules/sch-1";
    let response = json!({"schedule":{"id":"sch-1"}});
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/schedules", json!({"name":"Tick","prompt":"Check","compute":context,
            "cadence":{"kind":"cron","expression":"0 * * * *"}}), 201, response.clone()),
        exchange(route, json!({"compute":{"phase":"build"}}), 200, response.clone()),
        exchange(route, json!({"compute":null}), 200, response),
    ]);
    for args in [
        json!({"name":"Tick","prompt":"Check","cron":"0 * * * *","compute":context}),
        json!({"schedule_id":"sch-1","compute":{"phase":"build"}}),
        json!({"schedule_id":"sch-1","reset_compute":true}),
    ] {
        assert_eq!(assert_ok(skill.call("schedule_task", args))["schedule"]["id"], "sch-1");
    }
    worker.join().unwrap();
}

#[test]
fn schedules_support_once_recurring_listing_and_deletion() {
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "POST /v1/schedules",
            json!({"name":"Once","prompt":"Check","max_iterations":1,
            "target_thread_id":"thread-1","cadence":{"kind":"cron","expression":"0 12 * * *"}}),
            201,
            json!({"schedule":{"id":"sch-1","max_iterations":1}}),
        ),
        exchange(
            "POST /v1/schedules",
            json!({"name":"Recurring","prompt":"Check","status":"paused",
            "client_request_id":"sched_req-01.v2",
            "cadence":{"kind":"cron","expression":"30 12 * * *"}}),
            201,
            json!({"schedule":{"id":"sch-2"}}),
        ),
        exchange(
            "GET /v1/schedules?compact=1&category=custom",
            Value::Null,
            200,
            json!({"schedules":[{"id":"sch-1"},{"id":"sch-2"}]}),
        ),
        exchange(
            "DELETE /v1/schedules/sch-1",
            Value::Null,
            200,
            json!({"deleted":true,"id":"sch-1"}),
        ),
    ]);
    let once = skill.call(
        "schedule_task",
        json!({"name":"Once","prompt":"Check","cron":"0 12 * * *",
        "once":true,"target_thread_id":"thread-1"}),
    );
    assert_eq!(assert_ok(once)["schedule"]["max_iterations"], 1);
    let recurring = skill.call(
        "schedule_task",
        json!({"name":"Recurring","prompt":"Check","cron":"30 12 * * *","status":"paused",
        "client_request_id":"sched_req-01.v2"}),
    );
    assert_eq!(assert_ok(recurring)["schedule"]["id"], "sch-2");
    let listed = skill.call("schedule_list", json!({"category":"custom"}));
    assert_eq!(assert_ok(listed)["schedules"].as_array().unwrap().len(), 2);
    assert_eq!(
        assert_ok(skill.call("schedule_delete", json!({"id":"sch-1"})))["deleted"],
        true
    );
    worker.join().unwrap();
}

#[test]
fn schedule_notes_are_read_written_and_removed_by_key() {
    let notepad = json!({"notepad":{"schedule_id":"sch-1","entries":[]}});
    let (skill, worker) = spawn_daemon(vec![
        exchange("GET /v1/schedules/sch-1/notepad", Value::Null, 200, notepad.clone()),
        exchange(
            "PUT /v1/schedules/sch-1/notepad",
            json!({"key":"last seen","value":"v1"}),
            200,
            notepad.clone(),
        ),
        exchange(
            "PUT /v1/schedules/sch-1/notepad",
            json!({"key":"k","value":""}),
            200,
            notepad.clone(),
        ),
        exchange(
            "DELETE /v1/schedules/sch-1/notepad?key=last%20seen%26x",
            Value::Null,
            200,
            notepad.clone(),
        ),
    ]);
    for args in [
        json!({"id":"sch-1","action":"get"}),
        json!({"id":"sch-1","action":"set","key":"last seen","value":"v1"}),
        json!({"id":"sch-1","action":"set","key":"k","value":""}),
        json!({"id":"sch-1","action":"delete","key":"last seen&x"}),
    ] {
        assert_eq!(assert_ok(skill.call("schedule_notepad", args)), notepad);
    }
    worker.join().unwrap();
}

#[test]
fn worktrees_list_create_and_clean_remove_without_exposing_host_paths() {
    let row =
        json!({"id":"wt-1","branch":"feat/example","head_sha":"abc","path":"/tmp/fixture/wt-1"});
    let (skill, worker) = spawn_daemon(vec![
        exchange(
            "GET /v1/worktrees",
            Value::Null,
            200,
            json!({"worktrees":[row]}),
        ),
        exchange(
            "POST /v1/worktrees",
            json!({"id":"wt-1","branch":"feat/example","base_ref":"origin/main"}),
            201,
            json!({"worktree":row}),
        ),
        exchange(
            "DELETE /v1/worktrees/wt-1",
            Value::Null,
            200,
            json!({"worktree":{"id":"wt-1","removed":true,"path":"/tmp/fixture/wt-1"}}),
        ),
    ]);
    let list = assert_ok(skill.call("worktree_list", json!({})));
    assert_eq!(
        list["worktrees"][0],
        json!({"id":"wt-1","branch":"feat/example","head_sha":"abc"})
    );
    let create = skill.call(
        "worktree_create",
        json!({"id":"wt-1","branch":"feat/example","base_ref":"origin/main"}),
    );
    assert_eq!(assert_ok(create)["worktree"]["head_sha"], "abc");
    let remove = skill.call("worktree_remove", json!({"id":"wt-1"}));
    assert_eq!(
        assert_ok(remove)["worktree"],
        json!({"id":"wt-1","removed":true})
    );
    worker.join().unwrap();
}

include!("../src/tools/blackboard_tools_tests.rs");

#[test]
fn backlog_leases_reach_the_daemon_and_a_refusal_names_the_holder() {
    let lease = "0123456789abcdef0123456789abcdef";
    let won = json!({"ok":true,"item":{"id":"BL-0001"},"lease_id":lease,
        "claimed_by_host":"pc-a","worker_id":"w1","expires_at":"2026-01-01T00:15:00+00:00"});
    let (skill, worker) = spawn_daemon(vec![
        exchange("POST /v1/backlog/BL-0001/claim", json!({"worker_id":"w1","lease_ttl_s":60}), 200, won.clone()),
        exchange("POST /v1/backlog/claim-next", json!({"worker_id":"w2","slice_id":"s"}), 409,
            json!({"error":"already_claimed","claimed_by_host":"pc-a","worker_id":"w1","expires_at":"soon"})),
        exchange("POST /v1/backlog/BL-0001/heartbeat", json!({"lease_id":lease}), 200, json!({"ok":true})),
        exchange("POST /v1/backlog/BL-0001/release", json!({"lease_id":lease}), 503,
            json!({"error":{"code":"main_unreachable"}})),
        exchange("POST /v1/backlog/BL-0001/complete", json!({"lease_id":lease,"head_sha":"abcdef1"}), 200, json!({"ok":true})),
    ]);
    let claim = skill.call("backlog_claim", json!({"id":"BL-0001","worker_id":"w1","lease_ttl_s":60}));
    assert_eq!(assert_ok(claim), won);
    let lost = skill.call("backlog_claim_next", json!({"worker_id":"w2","slice_id":"s"}));
    assert!(lost.is_error);
    assert_eq!(lost.payload, json!({"ok":false,"reason":"already_claimed","http_status":409,
        "claimed_by_host":"pc-a","worker_id":"w1","expires_at":"soon"}));
    assert_ok(skill.call("backlog_heartbeat", json!({"id":"BL-0001","lease_id":lease})));
    let release = skill.call("backlog_release", json!({"id":"BL-0001","lease_id":lease}));
    assert!(release.is_error);
    assert_eq!(release.payload["reason"], "main_unreachable");
    assert_ok(skill.call("backlog_complete", json!({"id":"BL-0001","lease_id":lease,"head_sha":"abcdef1"})));
    worker.join().unwrap();
}

#[test]
fn schema_validation_rejects_invalid_requests_before_daemon_discovery() {
    let skill = SkillDir::new();
    for (name, args) in [
        ("orchestrator_capabilities", json!({"view":"short"})),
        ("orchestrator_capabilities", json!({"view":null})),
        ("orchestrator_capabilities", json!({"view":true})),
        (
            "orchestrator_capabilities",
            json!({"url":"http://example.invalid"}),
        ),
        ("thread_list", json!({"project":"x&limit=1"})),
        ("thread_read", json!({"id":"../escape"})),
        (
            "thread_launch",
            json!({"title":"Example","model":"test-model"}),
        ),
        ("thread_send", json!({"id":"thread-1","prompt":"  "})),
        ("thread_interrupt", json!({"id":"a/interrupt"})),
        ("thread_organize", json!({"id":"thread-1"})),
        ("schedule_list", json!({"compact":"true"})),
        (
            "schedule_task",
            json!({"name":"Test","prompt":"Check","cron":"0 1 * * *","once":true,"max_iterations":2}),
        ),
        ("schedule_delete", json!({"id":"../sch-1"})),
        ("schedule_notepad", json!({"id":"../sch-1","action":"get"})),
        ("schedule_notepad", json!({"id":"sch-1","action":"clear"})),
        ("schedule_notepad", json!({"id":"sch-1","action":"get","key":"a"})),
        ("schedule_notepad", json!({"id":"sch-1","action":"set","key":"a"})),
        ("schedule_notepad", json!({"id":"sch-1","action":"delete"})),
        (
            "schedule_notepad",
            json!({"id":"sch-1","action":"set","key":"a","value":"v".repeat(16 * 1024 + 1)}),
        ),
        // A monitor is a command the daemon runs. Agents cannot set one here.
        (
            "schedule_task",
            json!({"name":"Test","prompt":"Check","cron":"0 1 * * *","monitor":{"command":"git"}}),
        ),
        ("backlog_claim", json!({"id":"../x","worker_id":"w"})),
        ("backlog_claim", json!({"id":"BL-0001","worker_id":"w","lease_ttl_s":1})),
        ("backlog_claim_next", json!({"slice_id":"s"})),
        ("backlog_release", json!({"id":"BL-0001","force":true})),
        ("worktree_list", json!({"force":true})),
        ("worktree_create", json!({"id":"wt-1","branch":false})),
        ("worktree_remove", json!({"id":"wt-1","force":true})),
    ] {
        assert!(
            call_tool(name, args.as_object().unwrap(), &skill.0, None, 0.0).is_err(),
            "{name}"
        );
    }
}

#[test]
fn reports_unconfigured_unreachable_and_auth_rejected_daemon() {
    let skill = SkillDir::new();
    let missing = skill.call("thread_list", json!({}));
    assert!(missing.is_error);
    assert_eq!(missing.payload["reason"], "daemon_unconfigured");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    skill.publish(&listener);
    drop(listener);
    let offline = skill.call("thread_list", json!({}));
    assert!(offline.is_error);
    assert_eq!(offline.payload["reason"], "daemon_unreachable");

    let (skill, worker) = spawn_daemon(vec![exchange(
        "GET /v1/worktrees",
        Value::Null,
        401,
        json!({"error":{"message":TOKEN}}),
    )]);
    let rejected = skill.call("worktree_list", json!({}));
    assert!(rejected.is_error);
    assert_eq!(rejected.payload["reason"], "daemon_auth_rejected");
    assert!(!rejected.payload.to_string().contains(TOKEN));
    worker.join().unwrap();
}

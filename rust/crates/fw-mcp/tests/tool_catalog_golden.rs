//! Golden tests verifying default `DeferredProxy` worker and orchestrator startup frames,
//! 100% tool discoverability via `tool_search`, proxy dispatch via `tool_call`,
//! empty `"required": []` omission, `pr_watch`/`pr_unwatch` deduplication,
//! and `--eager-tools` CLI opt-out.

use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS};
use fw_mcp::strict_json::encode_frame;
use fw_mcp::tool_exposure::ToolExposureMode;
use fw_mcp::tool_profile::ToolProfile;
use fw_mcp::tools::list_tools_with_context;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const WORKER_BYTES: usize = 700;
const ORCHESTRATOR_BYTES: usize = 1_450;

struct FullFixture(PathBuf);

impl FullFixture {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-catalog-golden-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("daemon")).unwrap();
        fs::write(dir.join("collab.md"), "").unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "mcp_manager": {"mcp_tool": true},
                "dispatch_gate": {"mcp_tool": true},
                "pr_watch": {"enabled": true},
                "workflow_rules": {"coach": {
                    "mode": "on",
                    "mcp_tools_enabled": true,
                    "verifiers": ["N"]
                }}
            })
            .to_string(),
        )
        .unwrap();
        Self(dir)
    }

    fn collab(&self) -> PathBuf {
        self.0.join("collab.md")
    }

    fn server(&self, eager: bool) -> McpServer {
        let mut cfg = if eager {
            ServerConfig::eager(self.0.clone())
        } else {
            ServerConfig::new(self.0.clone())
        };
        cfg.fixed_now = Some(1_750_000_000.0);
        cfg.permission_mode = None;
        cfg.collab_file = Some(self.collab());
        cfg.pinned_agent = Some("N".into());
        McpServer::new(cfg)
    }
}

impl Drop for FullFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(server: &mut McpServer, id: i64, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .expect("json-rpc response")
}

fn assert_no_empty_required(node: &Value, path: &str) {
    match node {
        Value::Object(map) => {
            if let Some(req) = map.get("required") {
                assert!(
                    !req.as_array().is_some_and(Vec::is_empty),
                    "found empty required: [] at {path}: {node}"
                );
            }
            for (k, v) in map {
                assert_no_empty_required(v, &format!("{path}.{k}"));
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                assert_no_empty_required(item, &format!("{path}[{idx}]"));
            }
        }
        _ => {}
    }
}

#[test]
fn worker_and_orchestrator_share_a_deterministic_minimal_proxy() {
    let fx = FullFixture::new("startup");
    let mut orchestrator = fx.server(false);
    assert_eq!(orchestrator.config().exposure_mode, ToolExposureMode::DeferredProxy);
    let init = rpc(&mut orchestrator, 1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], false);

    let list = rpc(&mut orchestrator, 2, "tools/list", json!({}));
    let wire = encode_frame(&list, ORCHESTRATOR_BYTES).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["tool_search", "tool_call"]);
    assert_no_empty_required(&list, "startup");
    for tool_profile in [ToolProfile::Implementation, ToolProfile::Review, ToolProfile::Research] {
        let mut config = ServerConfig::new(fx.0.clone());
        config.tool_profile = tool_profile;
        let mut worker = McpServer::new(config);
        let frame = rpc(&mut worker, 2, "tools/list", json!({}));
        let bytes = encode_frame(&frame, WORKER_BYTES).unwrap();
        assert_eq!(bytes, wire);
        eprintln!("{tool_profile:?} worker={} B orchestrator={} B", bytes.len(), wire.len());
    }
}

#[test]
fn all_catalog_tools_including_preview_snapshot_and_fetch_url_are_discoverable_and_callable() {
    let fx = FullFixture::new("discover");
    let full_catalog = list_tools_with_context(&fx.0, Some(&fx.collab()), Some("N"));
    assert!(full_catalog.len() >= 65, "expected full catalog, got {}", full_catalog.len());

    // Schema hygiene across the entire catalog: no empty required:[], no duplicate pr_watch/pr_unwatch.
    assert_no_empty_required(&Value::Array(full_catalog.clone()), "full_catalog");
    let full_names: Vec<&str> = full_catalog
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(!full_names.contains(&"pr_watch"), "pr_watch must be aliased, not duplicated");
    assert!(!full_names.contains(&"pr_unwatch"), "pr_unwatch must be aliased, not duplicated");
    assert!(full_names.contains(&"watch_pull_request"));
    assert!(full_names.contains(&"unwatch_pull_request"));
    assert!(full_names.contains(&"preview_snapshot"));
    assert!(full_names.contains(&"fetch_url"));

    let mut server = fx.server(false);

    // Every tool in the full catalog is 100% discoverable via tool_search without mutating tools/list.
    let before_list = rpc(&mut server, 1, "tools/list", json!({}));
    for (idx, name) in full_names.iter().enumerate() {
        let search = rpc(
            &mut server,
            100 + idx as i64,
            "tools/call",
            json!({ "name": "tool_search", "arguments": { "query": name } }),
        );
        assert!(search.get("error").is_none(), "tool_search({name}) errored: {search}");
        let body: Value = serde_json::from_str(
            search["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        let found: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(found, [*name], "exact lookup of {name}");
        assert_eq!(body["tools"][0]["inputSchema"], full_catalog[idx]["inputSchema"], "{name}");
        if *name == "ci_logs" {
            let schema = &body["tools"][0]["inputSchema"];
            assert_eq!(schema["properties"]["view"]["enum"], json!(["full", "diagnostic"]));
            assert_eq!(schema["required"], json!(["id"]));
        }
    }
    let after_list = rpc(&mut server, 999, "tools/list", json!({}));
    assert_eq!(
        before_list["result"], after_list["result"],
        "DeferredProxy tools/list must never mutate after tool_search"
    );

    // Natural-language discovery + proxy dispatch for preview_snapshot, fetch_url, delegate_task,
    // usage_status, and legacy pr_watch / pr_unwatch aliases.
    for (query, expected) in [
        ("snapshot rendered page", "preview_snapshot"),
        ("fetch url github docs", "fetch_url"),
        ("delegate task child agent", "delegate_task"),
    ] {
        let search = rpc(
            &mut server,
            2000,
            "tools/call",
            json!({ "name": "tool_search", "arguments": { "query": query } }),
        );
        let body: Value = serde_json::from_str(
            search["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == expected),
            "natural query {query:?} did not surface {expected}: {body}"
        );
    }

    // Unknown tool through tool_call is refused; valid hidden tools dispatch via tool_call.
    let unknown_proxy = rpc(
        &mut server,
        2001,
        "tools/call",
        json!({ "name": "tool_call", "arguments": { "name": "nonexistent_tool", "arguments": {} } }),
    );
    assert_eq!(unknown_proxy["error"]["code"], ERR_INVALID_PARAMS);

    for (target, expected_err_or_ok) in [
        ("fetch_url", "url is required"),
        ("preview_snapshot", ""),
        ("pr_watch", "url must be an https pull request URL"),
        ("pr_unwatch", "id must be a watch id"),
    ] {
        let proxied = rpc(
            &mut server,
            2002,
            "tools/call",
            json!({ "name": "tool_call", "arguments": { "name": target, "arguments": {} } }),
        );
        if expected_err_or_ok.is_empty() {
            assert!(
                proxied.get("error").is_none(),
                "tool_call({target}) should reach daemon handler: {proxied}"
            );
        } else {
            let msg = proxied["error"]["message"].as_str().unwrap_or("");
            assert!(
                msg.contains(expected_err_or_ok),
                "tool_call({target}) expected {expected_err_or_ok:?}, got: {proxied}"
            );
        }
    }
}

#[test]
fn cli_defaults_to_deferred_proxy_and_supports_eager_tools_opt_out() {
    let fx = FullFixture::new("cli");
    let run_list = |extra_args: &[&str]| -> (Value, usize) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fw-mcp"));
        cmd.arg("--skill-dir").arg(&fx.0);
        for arg in extra_args {
            cmd.arg(arg);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fw-mcp");
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(
                stdin,
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{}}}}"#
            )
            .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let line = String::from_utf8(out.stdout).unwrap();
        let trimmed = line.trim();
        (serde_json::from_str(trimmed).unwrap(), line.len())
    };

    let (default_frame, default_bytes) = run_list(&[]);
    assert!(
        default_bytes <= WORKER_BYTES,
        "default CLI tools/list {} B exceeded {} B",
        default_bytes,
        WORKER_BYTES
    );
    assert_eq!(default_frame["result"]["tools"].as_array().unwrap().len(), 2);

    let (eager_frame, eager_bytes) = run_list(&["--eager-tools"]);
    assert!(eager_bytes > WORKER_BYTES);
    assert!(eager_frame["result"]["tools"].as_array().unwrap().len() >= 55);
}

fn search(server: &mut McpServer, args: Value) -> Value {
    let response = rpc(
        server,
        1,
        "tools/call",
        json!({"name":"tool_search","arguments":args}),
    );
    assert!(response.get("error").is_none(), "{response}");
    encode_frame(&response, 10_000).unwrap();
    let body: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    if let Some(structured) = response["result"].get("structuredContent") {
        assert_eq!(structured, &body);
    }
    body["tools"].clone()
}

#[test]
fn signatures_follow_every_sanitized_schema_and_support_explicit_detail() {
    let fx = FullFixture::new("signatures");
    let mut server = fx.server(false);
    for tool in list_tools_with_context(&fx.0, Some(&fx.collab()), Some("N")) {
        let args = json!({"query":tool["name"], "detail":"signature"});
        let matches = search(&mut server, args);
        let hit = &matches[0];
        assert_eq!(hit["name"], tool["name"]);
        assert!(hit.get("inputSchema").is_none());
        let description = hit["description"].as_str().unwrap();
        assert_eq!(description.lines().count(), 1);
        assert!(description.chars().count() <= 120);
        let schema = &tool["inputSchema"];
        let mut expected = json!({"required":{}, "optional":{}});
        for (name, property) in schema["properties"].as_object().unwrap() {
            let required = schema["required"]
                .as_array()
                .is_some_and(|keys| keys.contains(&json!(name)));
            let group = if required { "required" } else { "optional" };
            expected[group][name] = property["type"].clone();
        }
        for group in ["required", "optional"] {
            assert_eq!(hit[group], expected[group], "{hit}");
        }
    }

    let query = json!({"query":"usage"});
    let compact = search(&mut server, query.clone());
    assert_eq!(compact, search(&mut server, query));
    let full = search(&mut server, json!({"query":"usage", "detail":"full"}));
    assert_eq!(full[0]["name"], compact[0]["name"]);
    assert!(full[0]["inputSchema"].is_object());
    for invalid in [json!(null), json!("verbose"), json!(true)] {
        let res = rpc(
            &mut server,
            1,
            "tools/call",
            json!({
                "name":"tool_search","arguments":{"query":"usage","detail":invalid}
            }),
        );
        assert_eq!(res["error"]["code"], ERR_INVALID_PARAMS);
    }
}

#[test]
fn direct_calls_before_discovery_match_eager_and_proxy_dispatch_for_the_entire_catalog() {
    let fx = FullFixture::new("dispatch");
    let mut eager = fx.server(true);
    let mut direct = fx.server(false);
    let mut proxy = fx.server(false);
    let catalog = rpc(&mut eager, 1, "tools/list", json!({}));
    for tool in catalog["result"]["tools"].as_array().unwrap() {
        let name = &tool["name"];
        // Exercise actual handlers against isolated state. Missing mandatory
        // arguments exercise validation without performing live writes.
        let args = json!({"name":name, "arguments":{}});
        let expected = rpc(&mut eager, 2, "tools/call", args.clone());
        assert_ne!(expected["error"]["message"], "unknown tool", "{name}");
        assert_eq!(
            rpc(&mut direct, 2, "tools/call", args.clone()),
            expected,
            "{name}"
        );
        let wrapped = json!({"name":"tool_call", "arguments":args});
        assert_eq!(
            rpc(&mut proxy, 2, "tools/call", wrapped),
            expected,
            "{name}"
        );
    }
}

#[test]
fn natural_language_top_three_recall_covers_every_enabled_tool() {
    let fx = FullFixture::new("recall");
    let catalog = list_tools_with_context(&fx.0, Some(&fx.collab()), Some("N"));
    let registered: BTreeSet<_> = catalog
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let cases = [
        ("usage_status", "How much of my provider quota have I used"),
        ("queue_status", "What items are waiting in my work queue"),
        ("usage_history", "Show past consumption readings over time"),
        ("pace_status", "Am I ahead of my weekly burn rate"),
        ("rag_search", "Look through indexed documents for a phrase"),
        (
            "rag_document",
            "Show section headings from a markdown document",
        ),
        ("request_secret", "Ask the user for a password privately"),
        ("mcp_server_update", "Change a registered MCP server"),
        ("team_gate", "Can this pool accept more work"),
        ("delegate_task", "Assign this job to a child agent"),
        ("task_status", "How is my delegated job progressing"),
        ("task_list", "Which tasks have I delegated recently"),
        ("task_cancel", "Stop a running child task"),
        ("project_rules", "What rules apply to this repository"),
        (
            "dispatch_evaluate",
            "Predict model selection and effort before spawning",
        ),
        (
            "environment_link",
            "Pair another machine using a one time code",
        ),
        (
            "dispatch_t3",
            "Launch a worker with risk and isolation settings",
        ),
        (
            "project_memory_list",
            "Find saved memories for this project",
        ),
        ("project_memory_upsert", "Save a new project memory"),
        ("project_memory_delete", "Forget a stored project memory"),
        (
            "orchestrator_capabilities",
            "Which providers and models are authenticated",
        ),
        ("thread_list", "Show all local conversations"),
        (
            "thread_read",
            "Get the latest messages in this conversation",
        ),
        ("thread_launch", "Start a new conversation with a prompt"),
        (
            "create_threads",
            "Start several independent conversations at once",
        ),
        (
            "thread_send",
            "Continue an existing conversation with a follow up prompt",
        ),
        (
            "thread_interrupt",
            "Stop the active prompt in this conversation",
        ),
        ("thread_organize", "Archive and rename a conversation"),
        ("thread_bookmark", "Save or read a handoff bookmark for a thread"),
        ("thread_restore", "Restore a saved thread bookmark bundle"),
        ("thread_steer", "Queue steering guidance for a running thread"),
        ("message_send", "Deliver mail to another agent"),
        ("message_poll", "Check my inbox for new messages"),
        ("message_ack", "Mark a mailbox message as received"),
        ("schedule_task", "Remind me every Monday morning"),
        ("schedule_list", "What recurring jobs are configured"),
        ("schedule_delete", "Remove a recurring job"),
        ("schedule_notepad", "Save notes between scheduled runs"),
        ("backlog_claim", "Reserve a specific backlog item"),
        (
            "backlog_claim_next",
            "Pick the highest priority available task",
        ),
        ("backlog_heartbeat", "Extend my expiring lease"),
        ("backlog_release", "Give my claimed job back to the pool"),
        ("backlog_complete", "Mark a leased item finished"),
        ("blackboard_post", "Publish a note to a shared topic"),
        ("blackboard_read", "Fetch the next page of topic posts"),
        ("blackboard_ack", "Save my reader position on the board"),
        ("worktree_list", "Show managed git checkouts"),
        ("worktree_create", "Make an isolated git checkout"),
        ("worktree_remove", "Delete a clean git checkout"),
        ("worktree_diff", "Inspect git diff and status of a worktree"),
        (
            "device_list",
            "Which Android phones and simulators are connected",
        ),
        ("device_screenshot", "Take a picture of the phone screen"),
        ("device_action", "Tap a button on the emulator"),
        ("preview_status", "Is the shared browser available"),
        ("preview_open", "Navigate the browser to a web page"),
        (
            "preview_screenshot",
            "Capture an image of the current web page",
        ),
        (
            "preview_snapshot",
            "Read rendered DOM text after JavaScript runs",
        ),
        ("fetch_url", "Download JSON without a browser"),
        ("html_preview", "Check a local HTML chart before showing it"),
        ("html_render", "Display a sandboxed chart inline"),
        ("theme_set", "Change sidebar density and colors"),
        ("pr_list", "Show the pull requests being tracked"),
        ("ci_logs", "Why did the GitHub Actions check fail"),
        ("ci_rerun", "Retry failed build jobs"),
        ("watch_pull_request", "Notify me when PR reviews change"),
        ("unwatch_pull_request", "Stop monitoring this PR"),
        ("link_pull_request", "Attach a GitHub PR without polling"),
        ("unlink_pull_request", "Detach a PR from this thread"),
        ("collab_read", "Read recent entries in the shared channel"),
        ("collab_post", "Append an update to the collaboration log"),
        ("collab_status", "How active is the collaboration channel"),
        ("roster_status", "Which agents are idle on the roster"),
        (
            "collab_headers",
            "Show only the headings of channel entries",
        ),
        ("collab_fetch", "Retrieve entry bodies by anchor"),
        ("lesson_status", "How many coach lessons are active"),
        (
            "lesson_list",
            "Browse coaching lessons in chronological order",
        ),
        ("lesson_get", "Open a specific lesson by id"),
        ("lesson_search", "Find coaching advice by keyword"),
        ("lesson_match", "Which lessons apply to this prompt"),
        ("lesson_propose", "Suggest a new workflow lesson"),
        (
            "lesson_verify",
            "Submit a blind verdict on a proposed lesson",
        ),
    ];
    assert_eq!(
        cases.iter().map(|&(name, _)| name).collect::<BTreeSet<_>>(),
        registered
    );
    assert_top_three_recall(&mut fx.server(false), &cases);
}

#[test]
fn short_keyword_queries_also_meet_the_recall_floor() {
    let fx = FullFixture::new("keyword");
    let cases = [
        ("usage_status", "current Claude usage limits"),
        ("usage_history", "past quota windows"),
        ("queue_status", "inspect queued work"),
        ("pace_status", "weekly pace and reset"),
        ("delegate_task", "delegate a job to another worker"),
        ("task_list", "list delegated jobs"),
        ("task_status", "check progress of a task"),
        ("task_cancel", "cancel delegated work"),
        ("orchestrator_capabilities", "provider options and available models"),
        ("dispatch_evaluate", "dry run routing and approvals"),
        ("schedule_task", "set a reminder for tomorrow"),
        ("project_memory_upsert", "update an existing memory"),
        ("message_poll", "poll for unread mail"),
        ("thread_launch", "new thread in this project"),
        ("thread_send", "send a prompt to an existing thread"),
        ("thread_interrupt", "interrupt the current thread"),
        ("preview_snapshot", "extract text from a rendered page"),
        ("device_screenshot", "capture Android screen"),
        ("preview_screenshot", "take a browser screenshot"),
        ("environment_link", "link a peer machine"),
        ("rag_search", "search indexed conversations"),
        ("watch_pull_request", "watch github pull request"),
        ("ci_rerun", "rerun failed actions"),
        ("collab_headers", "read collab headers"),
        ("lesson_match", "match prompt to coach lessons"),
    ];
    assert_top_three_recall(&mut fx.server(false), &cases);
}

fn assert_top_three_recall(server: &mut McpServer, cases: &[(&str, &str)]) {
    let mut misses = Vec::new();
    for &(name, query) in cases {
        let hits = search(server, json!({"query":query}));
        let top: Vec<_> = hits
            .as_array()
            .unwrap()
            .iter()
            .take(3)
            .map(|hit| {
                assert!(hit.get("inputSchema").is_none(), "{query}");
                assert!(hit["required"].is_object() && hit["optional"].is_object());
                hit["name"].as_str().unwrap()
            })
            .collect();
        if !top.contains(&name) {
            misses.push(format!("{name} ({query}) -> {top:?}"));
        }
    }
    let hits = cases.len() - misses.len();
    eprintln!("Top 3: {hits}/{}; misses: {misses:?}", cases.len());
    assert!(hits * 100 >= 95 * cases.len(), "{misses:?}");
}

#[test]
fn dual_search_preserves_signatures_when_large_schemas_do_not_fit_twice() {
    let fx = FullFixture::new("dual");
    let mut config = fx.server(false).config().clone();
    config.compact.dual_output = true;
    let mut server = McpServer::new(config);
    let matches = search(
        &mut server,
        json!({"query":"delegate_task", "detail":"full"}),
    );
    assert_eq!(matches[0]["name"], "delegate_task");
    assert_eq!(matches[0]["required"]["prompt"], "string");
    let compact = search(&mut server, json!({"query":"thread"}));
    assert!(compact.as_array().unwrap().len() >= 3);
    assert!(compact
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| hit["optional"].is_object()));
}

#[test]
fn discovery_and_pre_search_calls_respect_the_role_scope() {
    let fx = FullFixture::new("scope");
    for mode in [ToolExposureMode::DeferredProxy, ToolExposureMode::Deferred] {
        let mut config = fx.server(false).config().clone();
        config.exposure_mode = mode;
        config.tool_profile = ToolProfile::Research;
        let mut server = McpServer::new(config);
        let forbidden = json!({"name":"delegate_task","arguments":{}});
        let response = rpc(&mut server, 1, "tools/call", forbidden);
        assert_eq!(response["error"]["message"], "unknown tool");
        let hits = search(
            &mut server,
            json!({"query":"delegate_task","detail":"full"}),
        );
        assert!(hits
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["name"] != "delegate_task"));
    }
}

#[test]
fn oversized_request_id_cannot_overflow_the_proxy_list() {
    let fx = FullFixture::new("long-id");
    let response = fx
        .server(false)
        .handle_value(json!({
            "jsonrpc":"2.0", "id":"x".repeat(1_000), "method":"tools/list"
        }))
        .unwrap();
    assert!(response["error"].is_object());
    encode_frame(&response, WORKER_BYTES).unwrap();
}

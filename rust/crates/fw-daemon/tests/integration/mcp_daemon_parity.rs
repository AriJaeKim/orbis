//! Live end-to-end parity suite driving real `fw-mcp` `McpServer` JSON-RPC calls
//! against an in-process `fw-daemon` `LoopbackServer`.

use chrono::{Duration as ChronoDuration, Utc};
use fw_daemon::{
    http::{BearerToken, LoopbackServer, Snapshot},
    runner::SessionService,
    schedules::{RecordOnlyDispatcher, ScheduleAccess, ScheduleService, ScheduleStore},
    threads::{DelegateState, NewDelegate, NewThread, ThreadKey, ThreadStore},
    web_host_routes::{PromptSteerQueue, WebHostConfig},
    worktrees::WorktreeService,
};
use fw_mcp::protocol::{ERR_INVALID_PARAMS, McpServer, ServerConfig};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";
static SEQ: AtomicUsize = AtomicUsize::new(0);

struct ParityFixture {
    root: PathBuf,
    skill_dir: PathBuf,
    wt_root: PathBuf,
    store: ThreadStore,
    sessions: Arc<SessionService>,
    schedules: Arc<ScheduleService>,
    steer_queue: Arc<PromptSteerQueue>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ParityFixture {
    fn new(label: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let root = base.join(format!("fw-mcp-parity-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let skill_dir = root.join("skill");
        let daemon_dir = skill_dir.join("daemon");
        let state_dir = root.join("state");
        let wt_root = root.join("worktrees");
        let repo_dir = root.join("repo");
        for dir in [&daemon_dir, &state_dir, &wt_root, &repo_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        init_git_repo(&repo_dir);

        let store = ThreadStore::open(&state_dir).unwrap();
        let sessions = Arc::new(SessionService::without_runner(store.clone()));
        let schedule_store = ScheduleStore::open(state_dir.join("schedules.json")).unwrap();
        let schedules = Arc::new(ScheduleService::new(
            schedule_store,
            Box::new(RecordOnlyDispatcher),
        ));
        let worktrees = Arc::new(WorktreeService::new(&wt_root, &repo_dir).unwrap());
        let web_host = WebHostConfig::new();
        let steer_queue = Arc::clone(&web_host.prompt_steer_queue);
        let server = LoopbackServer::bind(0, Some(BearerToken::new(TEST_TOKEN).unwrap()))
            .unwrap()
            .with_schedules(ScheduleAccess::Ready(Arc::clone(&schedules)))
            .with_web_host(web_host);
        let port = server.local_addr().unwrap().port();
        fs::write(
            daemon_dir.join("local-api.json"),
            json!({"http_port": port, "token": TEST_TOKEN}).to_string(),
        )
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_sessions = Arc::clone(&sessions);
        let worker = thread::spawn(move || {
            let status = Arc::new(json!({}));
            let providers = json!({});
            let snap = Snapshot {
                status: &status,
                providers: &providers,
            };
            let deadline = Instant::now() + Duration::from_secs(60);
            while !worker_stop.load(Ordering::Acquire) && Instant::now() < deadline {
                let served = server
                    .serve_one_with_services(
                        &snap,
                        Some(Arc::clone(&worker_sessions)),
                        Some(worktrees.as_ref()),
                    )
                    .expect("loopback serve_one");
                if !served {
                    thread::sleep(Duration::from_millis(2));
                }
            }
        });

        Self {
            root,
            skill_dir,
            wt_root,
            store,
            sessions,
            schedules,
            steer_queue,
            stop,
            worker: Some(worker),
        }
    }

    fn server(&self, eager: bool, permission_mode: Option<&str>) -> McpServer {
        let mut cfg = if eager {
            ServerConfig::eager(self.skill_dir.clone())
        } else {
            ServerConfig::new(self.skill_dir.clone())
        };
        cfg.permission_mode = permission_mode.map(str::to_owned);
        McpServer::new(cfg)
    }
}

impl Drop for ParityFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed with {status}");
}

fn init_git_repo(repo: &Path) {
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "parity@example.test"]);
    run_git(repo, &["config", "user.name", "Parity Test"]);
    fs::write(repo.join("README.md"), "line one\n").unwrap();
    run_git(repo, &["add", "README.md"]);
    run_git(repo, &["commit", "-m", "init"]);
}

fn call_rpc(server: &mut McpServer, id: i64, name: &str, arguments: Value) -> Value {
    server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .expect("json-rpc response")
}

fn call_proxy(server: &mut McpServer, id: i64, name: &str, arguments: Value) -> Value {
    call_rpc(
        server,
        id,
        "tool_call",
        json!({ "name": name, "arguments": arguments }),
    )
}

fn tool_payload(frame: &Value) -> (bool, Value) {
    assert!(frame.get("error").is_none(), "unexpected RPC error: {frame}");
    let is_error = frame["result"]["isError"].as_bool().unwrap();
    let text = frame["result"]["content"][0]["text"].as_str().unwrap();
    (is_error, serde_json::from_str(text).unwrap())
}

#[test]
fn daemon_error_codes_propagate_through_mcp_server() {
    let fx = ParityFixture::new("errcodes");
    let mut mcp = fx.server(false, None);

    // Seed one completed delegate so cancel returns 409 conflict.
    let now = Utc::now();
    fx.store
        .create_thread(
            NewThread {
                id: Some("thr-done".into()),
                title: "Done".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    fx.store
        .create_delegate(
            NewDelegate {
                id: Some("del-done".into()),
                parent_thread_id: "thr-done".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                worktree: None,
            },
            now,
        )
        .unwrap();
    fx.store
        .transition_delegate("del-done", DelegateState::Completed, Some("ok".into()), now)
        .unwrap();

    for (name, args, expected_status, expected_code) in [
        ("schedule_delete", json!({"id": "missing-sch"}), 404, "not_found"),
        ("schedule_task", json!({"schedule_id": "missing-sch", "run_now": true}), 404, "not_found"),
        ("schedule_notepad", json!({"id": "missing-sch", "action": "get"}), 404, "not_found"),
        ("thread_organize", json!({"id": "main-console", "archived": true}), 409, "main_console_protected"),
        ("thread_restore", json!({"id": "main-console"}), 404, "not_found"),
        ("worktree_diff", json!({"id": "missing-wt"}), 404, "not_found"),
        ("worktree_remove", json!({"id": "missing-wt"}), 404, "not_found"),
    ] {
        let (is_error, body) = tool_payload(&call_proxy(&mut mcp, 1, name, args));
        assert!(is_error, "{name}: {body}");
        assert_eq!(body["http_status"], expected_status, "{name}: {body}");
        assert_eq!(body["reason"], expected_code, "{name}: {body}");
    }

    let (is_error, cancel_body) = tool_payload(&call_proxy(
        &mut mcp,
        2,
        "task_cancel",
        json!({"task_id": "del-done", "reason": "late cancel"}),
    ));
    assert!(is_error, "{cancel_body}");
    assert_eq!(cancel_body["http_status"], 409, "{cancel_body}");
    assert_eq!(cancel_body["reason"], "daemon_http_error", "{cancel_body}");
    assert!(
        cancel_body["error"]["error"]["code"].is_string(),
        "expected daemon error.code in delegate error envelope: {cancel_body}"
    );
}

#[test]
fn read_only_and_auto_permission_gates_block_mutations_and_allow_reads_live() {
    let fx = ParityFixture::new("perm");
    let mut read_only = fx.server(false, Some("read_only"));
    let mut auto = fx.server(false, Some("auto"));

    // Read-only calls succeed live through DeferredProxy.
    for (name, args) in [
        ("schedule_list", json!({})),
        ("thread_list", json!({})),
        ("thread_read", json!({"id": "main-console"})),
        ("task_list", json!({})),
        ("worktree_list", json!({})),
    ] {
        let (is_error, body) = tool_payload(&call_proxy(&mut read_only, 10, name, args));
        assert!(!is_error, "{name} should succeed in read_only: {body}");
    }
    // Mixed read/write sub-actions (`schedule_notepad` get, `thread_bookmark` get, and
    // non-draining `thread_steer` get) pass the permission gate live.
    let (notepad_err, notepad_body) = tool_payload(&call_proxy(
        &mut read_only,
        11,
        "schedule_notepad",
        json!({"id": "missing-sch", "action": "get"}),
    ));
    assert!(notepad_err);
    assert_eq!(notepad_body["reason"], "not_found", "{notepad_body}");

    for (id_num, name, args) in [
        (12, "thread_bookmark", json!({"id": "main-console", "action": "get"})),
        (13, "thread_steer", json!({"id": "main-console", "action": "get"})),
        (14, "thread_steer", json!({"id": "main-console", "action": "get", "drain": false})),
    ] {
        for srv in [&mut read_only, &mut auto] {
            let (err, body) = tool_payload(&call_proxy(srv, id_num, name, args.clone()));
            assert!(!err, "{name} get should succeed under limited permission: {body}");
        }
    }

    let mutations = [
        ("schedule_task", json!({"name": "Blocked", "prompt": "noop", "cron": "0 * * * *"})),
        ("schedule_task", json!({"schedule_id": "missing-sch", "run_now": true})),
        ("schedule_delete", json!({"id": "missing-sch"})),
        ("schedule_notepad", json!({"id": "missing-sch", "action": "set", "key": "k", "value": "v"})),
        ("thread_organize", json!({"id": "main-console", "starred": true})),
        ("thread_bookmark", json!({"id": "main-console", "action": "save", "summary": "blocked"})),
        ("thread_restore", json!({"id": "main-console"})),
        ("thread_steer", json!({"id": "main-console", "action": "get", "drain": true})),
        ("thread_steer", json!({"id": "main-console", "action": "send", "message": "blocked"})),
        ("thread_steer", json!({"id": "main-console", "action": "ack", "ack_ids": ["steer_blocked_1"]})),
        ("worktree_create", json!({"id": "wt-blocked", "branch": "feat/blocked"})),
        ("worktree_remove", json!({"id": "wt-blocked"})),
        ("task_cancel", json!({"task_id": "missing-del", "reason": "blocked"})),
    ];

    for (name, args) in mutations {
        let ro_frame = call_proxy(&mut read_only, 20, name, args.clone());
        assert_eq!(
            ro_frame["error"]["code"], ERR_INVALID_PARAMS,
            "{name} must be hidden/denied in read_only: {ro_frame}"
        );
        let (auto_err, auto_body) = tool_payload(&call_proxy(&mut auto, 21, name, args));
        assert!(auto_err, "{name} must fail in auto");
        assert_eq!(auto_body["reason"], "tool_requires_full_access", "{name}: {auto_body}");
    }

    // Confirm zero mutating requests changed daemon state.
    assert!(fx.schedules.store().list().unwrap().is_empty());
    assert!(!fx.sessions.get_thread("main-console").unwrap().starred);
    assert!(
        fx.store
            .load_bookmark(&ThreadKey::parse("main-console").unwrap())
            .unwrap()
            .is_none()
    );
    assert!(fx.steer_queue.list("main-console").is_empty());
    assert!(!fx.wt_root.join("wt-blocked").exists());
}

#[test]
fn schedule_delegate_thread_and_worktree_round_trips_match_daemon_contracts() {
    let fx = ParityFixture::new("roundtrip");
    let mut mcp = fx.server(true, None);

    // 1. Schedules: create with qwen4/gemini/agy author_provider, patch, reset_compute, run_now, notepad, delete.
    for (idx, (provider, expected_canonical)) in [
        ("qwen4", "qwen4"),
        ("gemini", "antigravity"),
        ("agy", "antigravity"),
    ]
    .into_iter()
    .enumerate()
    {
        let (is_error, created) = tool_payload(&call_rpc(
            &mut mcp,
            100 + idx as i64,
            "schedule_task",
            json!({
                "name": format!("Parity {provider}"),
                "prompt": "check status",
                "cron": "0 * * * *",
                "reasoning_effort": "high",
                "compute": {
                    "phase": "audit",
                    "blind_review": true,
                    "author_provider": provider
                }
            }),
        ));
        assert!(!is_error, "{provider}: {created}");
        let sch_id = created["schedule"]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            created["schedule"]["compute"]["author_provider"], expected_canonical,
            "{created}"
        );
        if idx == 0 {
            let (patch_err, patched) = tool_payload(&call_rpc(
                &mut mcp,
                110,
                "schedule_task",
                json!({
                    "schedule_id": sch_id,
                    "name": "Parity patched",
                    "status": "paused",
                    "cron": "30 * * * *",
                    "reasoning_effort": "xhigh",
                    "compute": { "phase": "build" }
                }),
            ));
            assert!(!patch_err, "{patched}");
            assert_eq!(patched["schedule"]["name"], "Parity patched");
            assert_eq!(patched["schedule"]["status"], "paused");
            assert_eq!(patched["schedule"]["reasoning_effort"], "xhigh");
            assert_eq!(patched["schedule"]["cadence"]["expression"], "30 * * * *");
            assert_eq!(patched["schedule"]["compute"]["phase"], "build");

            let (reset_err, reset) = tool_payload(&call_rpc(
                &mut mcp,
                111,
                "schedule_task",
                json!({"schedule_id": sch_id, "reset_compute": true}),
            ));
            assert!(!reset_err, "{reset}");
            assert!(reset["schedule"]["compute"].is_null());

            let (run_err, queued) = tool_payload(&call_rpc(
                &mut mcp,
                112,
                "schedule_task",
                json!({"schedule_id": sch_id, "run_now": true}),
            ));
            assert!(!run_err, "{queued}");
            assert_eq!(queued["queued"], true);
            assert_eq!(queued["run_status"], "queued");
            assert!(queued["occurrence_id"].is_string());

            let (set_err, _) = tool_payload(&call_rpc(
                &mut mcp,
                113,
                "schedule_notepad",
                json!({"id": sch_id, "action": "set", "key": "checkpoint", "value": "v1"}),
            ));
            assert!(!set_err);
            let (get_err, note) = tool_payload(&call_rpc(
                &mut mcp,
                114,
                "schedule_notepad",
                json!({"id": sch_id, "action": "get"}),
            ));
            assert!(!get_err, "{note}");
            assert_eq!(note["notepad"]["entries"][0]["key"], "checkpoint");
        }
        let (del_err, deleted) = tool_payload(&call_rpc(
            &mut mcp,
            120 + idx as i64,
            "schedule_delete",
            json!({"id": sch_id}),
        ));
        assert!(!del_err, "{deleted}");
        assert_eq!(deleted["deleted"], true);
    }

    // 2. Threads: launch with project_id, organize starred, list, bookmark save/get, restore, steer send/get.
    let (launch_err, launched) = tool_payload(&call_rpc(
        &mut mcp,
        200,
        "thread_launch",
        json!({
            "id": "thr-parity",
            "title": "Parity Thread",
            "provider": "codex",
            "model": "gpt-6.3-astra",
            "project_id": "orbis.parity"
        }),
    ));
    assert!(!launch_err, "{launched}");
    let (org_err, organized) = tool_payload(&call_rpc(
        &mut mcp,
        201,
        "thread_organize",
        json!({"id": "thr-parity", "starred": true}),
    ));
    assert!(!org_err, "{organized}");
    assert_eq!(organized["thread"]["starred"], true);
    let (list_err, listed) = tool_payload(&call_rpc(
        &mut mcp,
        202,
        "thread_list",
        json!({"project": "orbis.parity"}),
    ));
    assert!(!list_err, "{listed}");
    assert_eq!(listed["threads"][0]["id"], "thr-parity");
    assert_eq!(listed["threads"][0]["starred"], true);

    let (bm_err, saved) = tool_payload(&call_rpc(
        &mut mcp,
        203,
        "thread_bookmark",
        json!({
            "id": "thr-parity",
            "action": "save",
            "source": "manual",
            "summary": "Live parity checkpoint",
            "active_goals": ["Verify MCP round-trip"],
            "next_step": "Restore bookmark"
        }),
    ));
    assert!(!bm_err, "{saved}");
    let sha = saved["content_sha256"].as_str().unwrap().to_owned();
    let (bm_get_err, fetched) = tool_payload(&call_rpc(
        &mut mcp,
        204,
        "thread_bookmark",
        json!({"id": "thr-parity", "action": "get"}),
    ));
    assert!(!bm_get_err, "{fetched}");
    assert_eq!(fetched["content_sha256"], sha);

    let (bad_res_err, bad_res) = tool_payload(&call_rpc(
        &mut mcp,
        205,
        "thread_restore",
        json!({"id": "thr-parity", "expected_sha256": "0".repeat(64)}),
    ));
    assert!(bad_res_err);
    assert_eq!(bad_res["http_status"], 409, "{bad_res}");
    let (res_err, restored) = tool_payload(&call_rpc(
        &mut mcp,
        206,
        "thread_restore",
        json!({"id": "thr-parity", "expected_sha256": sha.to_ascii_uppercase()}),
    ));
    assert!(!res_err, "{restored}");
    assert_eq!(restored["last_restore_sha"], sha);

    let (steer_send_err, steer_sent) = tool_payload(&call_rpc(
        &mut mcp,
        207,
        "thread_steer",
        json!({
            "id": "thr-parity",
            "action": "send",
            "message": "Focus on parity",
            "when_idle": "queue"
        }),
    ));
    assert!(!steer_send_err, "{steer_sent}");
    let (steer_get_err, steer_list) = tool_payload(&call_rpc(
        &mut mcp,
        208,
        "thread_steer",
        json!({"id": "thr-parity", "action": "get"}),
    ));
    assert!(!steer_get_err, "{steer_list}");
    assert_eq!(steer_list["queued_count"], 1);
    assert_eq!(steer_list["steers"][0]["message"], "Focus on parity");

    let (steer_drain_err, steer_claimed) = tool_payload(&call_rpc(
        &mut mcp,
        209,
        "thread_steer",
        json!({"id": "thr-parity", "action": "get", "drain": true}),
    ));
    assert!(!steer_drain_err, "{steer_claimed}");
    assert_eq!(steer_claimed["drained"], true);
    assert_eq!(steer_claimed["ack_required"], true);
    let claimed_id = steer_claimed["steers"][0]["id"].as_str().unwrap().to_owned();

    let (steer_ack_err, steer_acked) = tool_payload(&call_rpc(
        &mut mcp,
        210,
        "thread_steer",
        json!({"id": "thr-parity", "action": "ack", "ack_ids": [claimed_id]}),
    ));
    assert!(!steer_ack_err, "{steer_acked}");
    assert_eq!(steer_acked["acknowledged"], 1);

    let (steer_after_err, steer_after) = tool_payload(&call_rpc(
        &mut mcp,
        211,
        "thread_steer",
        json!({"id": "thr-parity", "action": "get", "drain": true}),
    ));
    assert!(!steer_after_err, "{steer_after}");
    assert_eq!(steer_after["queued_count"], 0);

    // 3. Delegates: task_list cursor pagination + task_cancel reason.
    let base_time = Utc::now() - ChronoDuration::seconds(30);
    for (id, offset) in [("del-older", 0), ("del-newer", 10)] {
        fx.store
            .create_delegate(
                NewDelegate {
                    id: Some(id.into()),
                    parent_thread_id: "thr-parity".into(),
                    provider: "codex".into(),
                    model: "gpt-6.3-astra".into(),
                    worktree: None,
                },
                base_time + ChronoDuration::seconds(offset),
            )
            .unwrap();
    }
    let (page1_err, page1) = tool_payload(&call_rpc(
        &mut mcp,
        300,
        "task_list",
        json!({"limit": 1}),
    ));
    assert!(!page1_err, "{page1}");
    assert_eq!(page1["result"]["total"], 2);
    assert_eq!(page1["result"]["has_more"], true);
    let first_id = page1["result"]["delegates"][0]["id"].as_str().unwrap();
    let cursor = page1["result"]["next_cursor"].as_str().unwrap();
    let (page2_err, page2) = tool_payload(&call_rpc(
        &mut mcp,
        301,
        "task_list",
        json!({"limit": 1, "cursor": cursor}),
    ));
    assert!(!page2_err, "{page2}");
    let second_id = page2["result"]["delegates"][0]["id"].as_str().unwrap();
    assert_ne!(first_id, second_id);
    assert_eq!(page2["result"]["has_more"], false);

    let (cancel_err, cancelled) = tool_payload(&call_rpc(
        &mut mcp,
        302,
        "task_cancel",
        json!({"task_id": "del-newer", "reason": "superseded:\n\tparity test"}),
    ));
    assert!(!cancel_err, "{cancelled}");
    assert_eq!(cancelled["result"]["delegate"]["state"], "cancelled");
    assert_eq!(
        cancelled["result"]["delegate"]["summary"],
        "superseded:\n\tparity test"
    );

    // 4. Worktrees: create, list, diff (full + stat_only), remove.
    let (wt_create_err, wt_created) = tool_payload(&call_rpc(
        &mut mcp,
        400,
        "worktree_create",
        json!({"id": "wt-parity", "branch": "feat/parity"}),
    ));
    assert!(!wt_create_err, "{wt_created}");
    let wt_readme = fx.wt_root.join("wt-parity").join("README.md");
    let original = fs::read_to_string(&wt_readme).unwrap();
    fs::write(&wt_readme, "line one\nline two\n").unwrap();

    let (wt_list_err, wt_list) = tool_payload(&call_rpc(&mut mcp, 401, "worktree_list", json!({})));
    assert!(!wt_list_err, "{wt_list}");
    assert_eq!(wt_list["worktrees"][0]["id"], "wt-parity");

    let (diff_err, diff_full) = tool_payload(&call_rpc(
        &mut mcp,
        402,
        "worktree_diff",
        json!({"id": "wt-parity", "max_bytes": 4096}),
    ));
    assert!(!diff_err, "{diff_full}");
    assert!(diff_full["diff"].as_str().unwrap().contains("+line two"));

    let (stat_err, diff_stat) = tool_payload(&call_rpc(
        &mut mcp,
        403,
        "worktree_diff",
        json!({"id": "wt-parity", "stat_only": true}),
    ));
    assert!(!stat_err, "{diff_stat}");
    assert!(diff_stat.get("diff").is_none());
    assert!(diff_stat["diff_stat"].as_str().unwrap().contains("README.md"));

    fs::write(&wt_readme, original).unwrap();
    let (wt_rm_err, wt_rm) = tool_payload(&call_rpc(
        &mut mcp,
        404,
        "worktree_remove",
        json!({"id": "wt-parity"}),
    ));
    assert!(!wt_rm_err, "{wt_rm}");
    assert_eq!(wt_rm["worktree"]["removed"], true);
}

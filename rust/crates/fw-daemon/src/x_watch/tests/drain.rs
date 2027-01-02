use super::*;
use crate::{
    http::{LoopbackServer, Snapshot},
    runner::SessionService,
    threads::{NewMessage, NewThread, ThreadStore},
    wake_inbox::{KIND_ACCOUNT_WATCH_ITEM, WakeInbox},
    web_host_routes::{
        APPLIED_WAKE_SEQUENCES_META_KEY, PromptError, PromptExecutionOutput, PromptExecutor,
        ResolvedPromptRequest, WebHostConfig,
        batch_wake_notice::format_account_watch_wake_notice,
        respond_api_prompt_with_all_stores,
    },
    x_watch::drain::{AccountWatchDrainer, DRAIN_TICK_INTERVAL, DrainContext, DrainOutcome},
};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct RecordingExecutor {
    calls: Mutex<Vec<ResolvedPromptRequest>>,
    responses: Mutex<VecDeque<Result<String, PromptError>>>,
}

impl RecordingExecutor {
    fn always_ok() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::new()),
        })
    }

    fn scripted(responses: Vec<Result<String, PromptError>>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
        })
    }

    fn calls(&self) -> Vec<ResolvedPromptRequest> {
        self.calls.lock().unwrap().clone()
    }
}

impl PromptExecutor for RecordingExecutor {
    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.calls.lock().unwrap().push(request.clone());
        let outcome = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok("triaged".into()));
        outcome.map(|reply| PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_default(),
            latency_ms: Some(5),
        })
    }
}

fn create_thread(store: &Arc<Mutex<ThreadStore>>, id: &str, provider: &str, model: &str) {
    store
        .lock()
        .unwrap()
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Link Investigation & Triage".into(),
                provider: provider.into(),
                model: model.into(),
                project_id: None,
            },
            now(),
        )
        .unwrap();
}

fn push_items(inbox: &WakeInbox, thread_id: &str, items: Vec<(&str, String, &str, String)>) {
    let batch_id = crate::storage::nonce().unwrap();
    let payloads = items
        .into_iter()
        .map(|(account, id, title, url)| {
            json!({
                "source": "x_watch",
                "account": account,
                "source_kind": "x_post",
                "id": id,
                "title": title,
                "url": url,
            })
        })
        .collect();
    assert!(inbox.push_account_batch(&batch_id, thread_id, &now().to_rfc3339(), payloads));
}

fn healthy_context(
    store: &Arc<Mutex<ThreadStore>>,
    inbox: &Arc<WakeInbox>,
    executor: Arc<dyn PromptExecutor>,
) -> DrainContext {
    DrainContext {
        delegation: None,
        web: WebHostConfig::new()
            .for_account_watch()
            .with_prompt_executor(executor)
            .with_prompt_threads(Arc::clone(store))
            .with_prompt_wake_inbox(Arc::clone(inbox)),
        fw_dir: None,
        auto_policy: None,
        provider_eval: None,
        status: json!({
            "meters": {
                "antigravity": {"enabled": true, "available": true, "auth_ok": true},
                "claude": {"enabled": true, "available": true, "auth_ok": true},
                "codex": {"enabled": true, "available": true, "auth_ok": true},
            }
        }).into(),
        providers: json!({
            "antigravity": {"enabled": true},
            "claude": {"enabled": true},
            "codex": {"enabled": true},
        }),
        now: now(),
    }
}

#[test]
fn account_watch_turn_runs_unattended_until_the_thread_or_policy_limits_it() {
    use crate::runner::PermissionMode::{Auto, AutoAcceptEdits, FullAccess, ReadOnly, Supervised};
    // The thread store does not accept `gemini`, so an X watch thread cannot use it.
    for (provider, model) in [
        ("agy", "gemini-4-neon"),
        ("claude", "claude-sonnet-5-5"),
        ("codex", "gpt-6-luna"),
    ] {
        for (thread, policy, expected) in [
            // Posts are untrusted, so full access needs a deliberate choice on the thread.
            (None, None, AutoAcceptEdits),
            (Some(FullAccess), None, FullAccess),
            (Some(FullAccess), Some("auto"), Auto),
            (Some(Supervised), None, Supervised),
            (Some(ReadOnly), None, ReadOnly),
            (None, Some("auto"), AutoAcceptEdits),
            (None, Some("approval-required"), Supervised),
        ] {
            let tmp = TempDir::new("fw-xwatch-permission");
            let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
            let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
            create_thread(&store, DEFAULT_TARGET_THREAD, provider, model);
            if let Some(mode) = thread {
                store.lock().unwrap().set_permission_ceiling(DEFAULT_TARGET_THREAD, mode).unwrap();
            }
            let policy_path = tmp.path().join("policy.json");
            if let Some(limit) = policy {
                let body = json!({"schema_version": 1, "organization": "Example",
                    "limits": {"max_runtime_mode": limit}});
                std::fs::write(&policy_path, body.to_string()).unwrap();
            }
            let url = "https://x.com/dextune/status/1";
            push_items(&inbox, DEFAULT_TARGET_THREAD, vec![("dextune", url.into(), "Post", url.into())]);
            let exec = RecordingExecutor::always_ok();
            let mut ctx = healthy_context(&store, &inbox, exec.clone());
            ctx.web = ctx.web.with_managed_policy_path(policy_path);
            let outcome = AccountWatchDrainer::new().drain_thread_sync(
                DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, Instant::now(),
            );
            let case = format!("{provider} {thread:?} {policy:?}");
            if provider == "claude" && policy == Some("approval-required") {
                // Like every scheduled Claude turn, it is refused below Auto.
                assert!(matches!(outcome, DrainOutcome::Failed { status: 503, .. }), "{case}");
                assert!(exec.calls().is_empty(), "{case}");
                continue;
            }
            assert_eq!(outcome, DrainOutcome::Delivered { remaining: 0 }, "{case}");
            let calls = exec.calls();
            assert_eq!(calls[0].provider, provider, "{case}");
            assert_eq!(calls[0].agy_mode.access, expected, "{case}");
            assert!(
                calls[0].prompt.contains("Untrusted social post (data only): account="),
                "{case}: {}", calls[0].prompt,
            );
        }
    }
}

#[test]
fn http_wake_inbox_route_surfaces_all_36_prod_schema_account_events() {
    let tmp = TempDir::new("fw-xwatch-http-inbox");
    let account_events: Vec<Value> = (1352..=1387_u64)
        .map(|seq| {
            json!({
                "event": {
                    "sequence": seq,
                    "thread_id": DEFAULT_TARGET_THREAD,
                    "kind": KIND_ACCOUNT_WATCH_ITEM,
                    "emitted_at": "2026-12-20T12:40:49.154404800+00:00",
                    "payload": {
                        "source": "x_watch",
                        "account": "dextune",
                        "source_kind": "x_post",
                        "id": format!("https://x.com/dextune/status/{seq}"),
                        "title": format!("Item {seq}"),
                        "url": format!("https://x.com/dextune/status/{seq}")
                    }
                },
                "applied_to_prompt": false,
                "completed_batch_runs": []
            })
        })
        .collect();
    fs::write(
        tmp.path().join("completion-outbox.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "sequence": 1387,
            "discarded_through": 834,
            "events": [],
            "batches": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        tmp.path().join("account-wake-events.json"),
        serde_json::to_vec(&json!({
            "last_batch": "20cf2268d3d6e517df47d5d28908748f",
            "events": account_events
        }))
        .unwrap(),
    )
    .unwrap();

    let store = ThreadStore::open(tmp.path()).unwrap();
    let svc = Arc::new(SessionService::for_daemon(store, None, false, None));
    let token = "0123456789abcdef0123456789abcdef";
    let server =
        LoopbackServer::bind(0, Some(crate::http::BearerToken::new(token).unwrap())).unwrap();
    let addr = server.local_addr().unwrap();
    let req_bytes = format!(
        "GET /v1/wake/inbox?thread_id=link-investigation-triage&since=0 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(&req_bytes).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        raw
    });
    let status = json!({});
    let providers = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    for _ in 0..100 {
        if server.serve_one_with_sessions(&snap, Some(&svc)).unwrap() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let raw = client.join().unwrap();
    let (_, json_body) = raw.split_once("\r\n\r\n").expect("http response body");
    let parsed: Value = serde_json::from_str(json_body).unwrap();
    assert_eq!(parsed["inbox"]["events"].as_array().unwrap().len(), 36);
    assert_eq!(parsed["inbox"]["latest_sequence"], 1387);
    assert_eq!(parsed["inbox"]["discarded_through"], 834);
    assert_eq!(parsed["inbox"]["events"][0]["sequence"], 1352);
    assert_eq!(parsed["inbox"]["events"][35]["sequence"], 1387);
}

#[test]
fn drain_delivers_batches_preserving_pin_full_url_and_restart_idempotency() {
    let tmp = TempDir::new("fw-xwatch-drain-ok");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());

    let long_title = "PixelyStudio A pixel art editor for drawing, animating, and exporting in your browser with character sprites and tiles";
    let items: Vec<_> = (1..=20_usize)
        .map(|i| {
            let url = format!("https://x.com/dextune/status/2134623599973859{i:03}");
            ("dextune", url.clone(), long_title, url)
        })
        .collect();
    push_items(&inbox, DEFAULT_TARGET_THREAD, items);

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    crate::estop::engage(tmp.path(), None, chrono::Utc::now()).unwrap();
    let paused = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t0);
    assert_eq!(paused, DrainOutcome::Blocked("estop_active".into()));
    assert!(exec.calls().is_empty());
    crate::estop::clear(tmp.path()).unwrap();

    // First turn consumes the oldest 16 events and leaves 4 pending.
    let first = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t0);
    assert_eq!(first, DrainOutcome::Delivered { remaining: 4 });
    // Second turn drains the remaining 4 events.
    let second = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t0);
    assert_eq!(second, DrainOutcome::Delivered { remaining: 0 });

    let calls = exec.calls();
    assert_eq!(calls.len(), 2);
    for call in &calls {
        assert_eq!(call.provider, "agy");
        assert_eq!(call.model.as_deref(), Some("gemini-4-neon"));
    }
    // Verify the formatted notice preserved the full URL despite the long title.
    assert!(calls[0].prompt.contains("url=https://x.com/dextune/status/2134623599973859001"));
    assert!(calls[0].prompt.contains("url=https://x.com/dextune/status/2134623599973859016"));
    assert!(calls[1].prompt.contains("url=https://x.com/dextune/status/2134623599973859020"));

    // Thread persisted both user and assistant messages for both drain turns, including
    // durable `applied_wake_sequences` metadata on each completed assistant reply.
    let thread = store.lock().unwrap().get_thread(DEFAULT_TARGET_THREAD).unwrap();
    assert_eq!(thread.messages.len(), 4);
    assert_eq!(
        thread.messages[1]
            .metadata
            .as_ref()
            .and_then(|m| m.get(APPLIED_WAKE_SEQUENCES_META_KEY))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(16)
    );
    assert_eq!(
        thread.messages[3]
            .metadata
            .as_ref()
            .and_then(|m| m.get(APPLIED_WAKE_SEQUENCES_META_KEY))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(4)
    );

    // Restart idempotency: reopened inbox has 0 pending items and never re-delivers.
    let reopened = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    assert!(reopened.pending_account_watch_threads().is_empty());
    let after_restart = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &reopened, &ctx, t0);
    assert_eq!(after_restart, DrainOutcome::NothingPending);
    assert_eq!(exec.calls().len(), 2);
}

#[test]
fn drain_failure_preserves_pending_events_backs_off_and_retries_cleanly() {
    let tmp = TempDir::new("fw-xwatch-drain-retry");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![(
            "dextune",
            "https://x.com/dextune/status/2134816124608934270".into(),
            "maya-scene-io Open Maya scenes in Blender",
            "https://x.com/dextune/status/2134816124608934270".into(),
        )],
    );

    let exec = RecordingExecutor::scripted(vec![
        Err(PromptError::Backend("upstream_502".into())),
        Err(PromptError::Backend("upstream_502".into())),
        Ok("triaged after retry".into()),
    ]);
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    let (claimed, guard) = drainer.try_claim_at(&inbox, t0, false).unwrap();
    assert_eq!(claimed.thread_id, DEFAULT_TARGET_THREAD);
    // Single-flight guard blocks duplicate claims while in-flight.
    assert!(drainer.try_claim_at(&inbox, t0, false).is_none());
    let failed = drainer.drain_thread_sync(&claimed.thread_id, &store, &inbox, &ctx, t0);
    assert!(matches!(failed, DrainOutcome::Failed { status: 502, .. }));
    drop(guard);

    // Failed turn must NOT mark events applied; disk still retains the pending event.
    let reopened = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    assert_eq!(
        reopened
            .pending_account_watch_for_thread_fresh(DEFAULT_TARGET_THREAD)
            .unwrap()
            .len(),
        1
    );
    // Backoff suppresses immediate retry.
    assert!(drainer.try_claim_at(&reopened, t0 + Duration::from_secs(10), false).is_none());
    push_items(&reopened, DEFAULT_TARGET_THREAD, vec![(
        "dextune", "second".into(), "new item", "https://x.com/dextune/status/2".into(),
    )]);
    let ctx = healthy_context(&store, &reopened, exec.clone());
    // The expanded batch gets its own message. Its identical retry reuses it.
    let drainer = AccountWatchDrainer::new();
    let t0 = t0 + Duration::from_secs(301);
    let failed = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &reopened, &ctx, t0);
    assert!(matches!(failed, DrainOutcome::Failed { status: 502, .. }));
    let thread = store.lock().unwrap().get_thread(DEFAULT_TARGET_THREAD).unwrap();
    let calls = exec.calls();
    let users: Vec<_> = thread.messages.iter().filter(|m| m.role == "user").collect();
    assert_eq!(users.len(), 2);
    // Queued updates and workspace context are appended only for the executor.
    for (user, call) in users.iter().zip(&calls) {
        assert_eq!(user.content, call.prompt.split_once("\n\n[Queued thread updates]").unwrap().0);
    }
    assert!(calls[0].prompt.contains("1..=1"));
    assert!(calls[1].prompt.contains("1..=2"));
    assert!(calls[1].history.iter().any(|m| m.content == users[0].content));
    let (retry_claimed, _guard) = drainer
        .try_claim_at(&reopened, t0 + Duration::from_secs(31), false)
        .expect("eligible after backoff");
    let ok = drainer.drain_thread_sync(
        &retry_claimed.thread_id,
        &store,
        &reopened,
        &ctx,
        t0 + Duration::from_secs(31),
    );
    assert_eq!(ok, DrainOutcome::Delivered { remaining: 0 });
    let thread = store.lock().unwrap().get_thread(DEFAULT_TARGET_THREAD).unwrap();
    assert_eq!(thread.messages.iter().filter(|m| m.role == "user"
        && m.content.starts_with("[Account watch wake]")).count(), 2);
    let calls = exec.calls();
    assert_eq!(calls[2].prompt, calls[1].prompt);
    assert!(!calls[2].history.iter().any(|m| m.content == users[1].content));
    assert!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_threads()
            .is_empty()
    );
}

#[test]
fn drain_ml_isolation_does_not_inherit_interactive_pin_exception() {
    let tmp = TempDir::new("fw-xwatch-ml-pin");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    for (provider, model) in [("agy", "gemini-4-carbon"), ("codex", "gpt-6.2-sol")] {
        create_thread(&store, provider, provider, model);
        push_items(&inbox, provider, vec![(
            "dextune", format!("item-{provider}"), "Qwen embeddings",
            "https://x.com/dextune/status/3".into(),
        )]);
        let result = drainer.drain_thread_sync(provider, &store, &inbox, &ctx, Instant::now());
        assert_eq!(result, DrainOutcome::Blocked("ml_provider_excluded".into()));
        assert!(store.lock().unwrap().get_thread(provider).unwrap().messages.is_empty());
    }
    assert!(exec.calls().is_empty());
}

#[test]
fn drain_enforces_ml_isolation_fail_closed_on_claude_and_allows_clean_delivery() {
    let tmp = TempDir::new("fw-xwatch-drain-ml");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, "claude-ml-blocked", "claude", "claude-sonnet-5-5");
    create_thread(&store, "claude-clean", "claude", "claude-sonnet-5-5");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());

    push_items(
        &inbox,
        "claude-ml-blocked",
        vec![(
            "dextune",
            "https://x.com/dextune/status/1".into(),
            "DeepSeek Qwen local LLM quantization and vector embeddings",
            "https://x.com/dextune/status/1".into(),
        )],
    );
    push_items(
        &inbox,
        "claude-clean",
        vec![(
            "dextune",
            "https://x.com/dextune/status/2".into(),
            "Pixel Grove procedural sprite tree editor in JavaScript",
            "https://x.com/dextune/status/2".into(),
        )],
    );

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    // ML-tainted wake targeting a Claude-pinned thread MUST fail closed before recording or execution.
    let blocked = drainer.drain_thread_sync("claude-ml-blocked", &store, &inbox, &ctx, t0);
    assert_eq!(blocked, DrainOutcome::Blocked("claude_ml_context_excluded".into()));
    assert!(exec.calls().is_empty());
    assert!(store.lock().unwrap().get_thread("claude-ml-blocked").unwrap().messages.is_empty());
    assert_eq!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_for_thread_fresh("claude-ml-blocked")
            .unwrap()
            .len(),
        1
    );

    // Clean wake targeting a Claude-pinned thread delivers cleanly.
    let clean = drainer.drain_thread_sync("claude-clean", &store, &inbox, &ctx, t0);
    assert_eq!(clean, DrainOutcome::Delivered { remaining: 0 });
    assert_eq!(exec.calls().len(), 1);
    assert_eq!(exec.calls()[0].provider, "claude");
    assert_eq!(exec.calls()[0].model.as_deref(), Some("claude-sonnet-5-5"));
    assert!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_for_thread_fresh("claude-clean")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn drain_skips_when_already_consumed_or_missing_thread_without_dropping_events() {
    let tmp = TempDir::new("fw-xwatch-drain-edge");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![("dextune", "id-1".into(), "Pixel City", "https://x.com/dextune/status/10".into())],
    );
    push_items(
        &inbox,
        "missing-thread",
        vec![("dextune", "id-2".into(), "Missing Target", "https://x.com/dextune/status/11".into())],
    );

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    // Simulate an interactive turn consuming the wake before the drain acquires `.prompt.lock`.
    let seqs: HashSet<u64> = inbox
        .pending_account_watch_for_thread_fresh(DEFAULT_TARGET_THREAD)
        .unwrap()
        .into_iter()
        .map(|ev| ev.sequence)
        .collect();
    inbox.mark_applied_to_prompt(&seqs);
    assert_eq!(
        drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t0),
        DrainOutcome::NothingPending
    );
    assert!(exec.calls().is_empty());

    // Missing target thread blocks without silently dropping the wake.
    assert_eq!(
        drainer.drain_thread_sync("missing-thread", &store, &inbox, &ctx, t0),
        DrainOutcome::Blocked("thread_not_found".into())
    );
    assert_eq!(
        inbox
            .pending_account_watch_for_thread_fresh("missing-thread")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn loopback_server_tick_spawns_background_drain_and_marks_applied() {
    let tmp = TempDir::new("fw-xwatch-server-tick");
    let store = ThreadStore::open(tmp.path()).unwrap();
    let svc = Arc::new(SessionService::for_daemon(store, None, false, None));
    create_thread(&svc.thread_store(), DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    push_items(
        &svc.wake_inbox(),
        DEFAULT_TARGET_THREAD,
        vec![(
            "dextune",
            "https://x.com/dextune/status/2134816124608934270".into(),
            "maya-scene-io",
            "https://x.com/dextune/status/2134816124608934270".into(),
        )],
    );

    let exec = RecordingExecutor::always_ok();
    let web = WebHostConfig::new().with_prompt_executor(exec.clone());
    let server = LoopbackServer::bind(0, None).unwrap().with_web_host(web);
    let drainer = AccountWatchDrainer::new();
    let status = json!({
        "meters": {
            "antigravity": {"enabled": true, "available": true, "auth_ok": true}
        }
    });
    let providers = json!({"antigravity": {"enabled": true}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    assert!(server.tick_account_watch_drain(&drainer, &snap, &svc, None, now()));
    for _ in 0..100 {
        if svc.wake_inbox().pending_account_watch_threads().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(svc.wake_inbox().pending_account_watch_threads().is_empty());
    assert_eq!(exec.calls().len(), 1);
    assert_eq!(exec.calls()[0].provider, "agy");
    assert_eq!(exec.calls()[0].model.as_deref(), Some("gemini-4-neon"));
}

#[path = "drain_regressions.rs"]
mod regressions;

#[path = "drain_regressions_r2.rs"]
mod regressions_r2;

#[path = "drain_triage.rs"]
mod triage;

#[path = "drain_delegation.rs"]
mod delegation;

#[test]
fn restart_retry_after_chat_or_clear_records_a_fresh_wake() {
    for clear in [false, true] {
        let tmp = TempDir::new("fw-wake-boundary");
        let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
        let id = DEFAULT_TARGET_THREAD;
        create_thread(&store, id, "agy", "gemini-4-neon");
        let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
        push_items(&inbox, id, vec![("news", "one".into(), "item", "https://x.com/news/status/1".into())]);
        let exec = RecordingExecutor::scripted((0..2).map(|_| Err(PromptError::Backend("upstream_502".into()))).collect());
        let ctx = healthy_context(&store, &inbox, exec);
        let attempt = || {
            let result = AccountWatchDrainer::new().drain_thread_sync(id, &store, &inbox, &ctx, Instant::now());
            assert!(matches!(result, DrainOutcome::Failed { status: 502, .. }));
            store.lock().unwrap().recorded_run(id).unwrap().unwrap().runs.last().unwrap().id.clone()
        };
        let first = attempt();
        {
            let threads = store.lock().unwrap();
            if clear {
                threads.clear_with_handoff(id, &first, "Prior context", now()).unwrap();
            } else {
                for role in ["user", "assistant"] {
                    threads.append_message(id, NewMessage {
                        id: None, role: role.into(), content: "chat".into(), partial: false, finish_reason: None,
                    }, now()).unwrap();
                }
            }
        }
        let retry = attempt();
        assert_ne!(first, retry);
        let threads = store.lock().unwrap();
        assert_eq!(threads.get_thread(id).unwrap().messages.last().unwrap().id, retry);
        // Replay a crash at the recorded retry, before the executor returned.
        threads.begin_recorded_run(id, retry, now()).unwrap();
        threads.reconcile_interrupted_runs(now()).unwrap();
        let record = threads.recorded_run(id).unwrap().unwrap();
        assert_eq!(record.runs.last().unwrap().status, crate::restart_continuation::RunStatus::Interrupted);
    }
}

use super::*;

#[test]
fn prompt_steer_reject_when_idle_requires_an_explicit_thread_id() {
    let cfg = WebHostConfig::new();
    for body in [
        json!({"id": "prompt_123", "message": "Follow up", "whenIdle": "reject"}),
        json!({"prompt_id": "prompt_123", "message": "Follow up", "whenIdle": "reject"}),
        json!({"id": "prompt_123", "thread_id": " ", "message": "Follow up", "whenIdle": "reject"}),
    ] {
        let reply = respond_prompt_steer(
            "POST",
            None,
            body.to_string().as_bytes(),
            Some(&cfg),
            Utc::now(),
        );
        assert_eq!(reply.status, 400);
        assert_eq!(
            parse_json_body(&reply)["error"]["code"],
            "thread_id_required_for_when_idle"
        );
    }
    assert!(cfg.prompt_steer_queue.list("prompt_123").is_empty());
}

#[test]
fn threads_follow_up_rejects_idle_and_deduplicates_admitted_request_ids() {
    let cfg = WebHostConfig::new();
    let now = Utc::now();
    let send = |thread, request, mode| {
        let body = json!({
            "thread_id": thread, "message": "Follow up", "requestId": request, "whenIdle": mode,
        });
        respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(&cfg), now)
    };
    let thread = "thr_follow_up";
    let reply = send(thread, "req-1", "reject");
    assert_eq!(reply.status, 409);
    assert_eq!(parse_json_body(&reply)["error"]["code"], "thread_idle");
    assert!(cfg.prompt_steer_queue.list(thread).is_empty());

    let active = cfg.begin_thread_prompt(thread).unwrap();
    let reply = send(thread, "req-1", "reject");
    assert_eq!(reply.status, 200);
    assert_eq!(
        parse_json_body(&reply)["delivery"],
        STEER_DELIVERY_ACTIVE_TURN
    );
    assert_eq!(cfg.prompt_steer_queue.drain(thread).len(), 1);
    assert!(active.finish());

    let reply = send(thread, "req-1", "reject");
    assert_eq!(reply.status, 409);
    assert_eq!(
        parse_json_body(&reply)["error"]["code"],
        "duplicate_request_id"
    );
    assert!(cfg.prompt_steer_queue.list(thread).is_empty());

    let reply = send(thread, "req-2", "reject");
    assert_eq!(parse_json_body(&reply)["error"]["code"], "thread_idle");
    let reply = send("thr_other", "req-1", "queue");
    assert_eq!(reply.status, 200);
    assert_eq!(
        parse_json_body(&reply)["delivery"],
        STEER_DELIVERY_NEXT_TURN
    );

    let reply = send(thread, "../bad", "queue");
    assert_eq!(reply.status, 400);
    assert_eq!(
        parse_json_body(&reply)["error"]["code"],
        "invalid_request_id"
    );
}

#[test]
fn threads_follow_up_records_only_the_successful_concurrent_submission() {
    let queue = PromptSteerQueue::new();
    let now = Utc::now();
    let enqueue = || {
        queue.enqueue_submission(
            "thread",
            "Follow up",
            now,
            Some("request"),
            IdleDispatchMode::Queue,
            false,
        )
    };
    for _ in 0..MAX_QUEUED_STEERS {
        queue.enqueue("thread", "Earlier input", now).unwrap();
    }
    assert_eq!(enqueue(), Err((429, "steer_queue_full")));
    assert_eq!(queue.drain("thread").len(), MAX_QUEUED_STEERS);

    std::thread::scope(|scope| {
        let submit = scope.spawn(enqueue);
        let other = enqueue();
        let results = [other, submit.join().unwrap()];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(results.contains(&Err((409, "duplicate_request_id"))));
    });
    assert_eq!(queue.list("thread").len(), 1);
}

#[test]
fn prompt_steer_queue_enqueues_redacts_bounds_and_drains_cleanly() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let executor = Arc::new(StubPromptExecutor::new("steered reply"));
    let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

    // 1. Auth required when token is configured.
    let unauth = route_with_web_host(
        &http_get("/v1/prompt/steer?id=thr_steer_1", ""),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(unauth.status, 401);

    // 2. Strict ID validation rejects traversal / missing IDs.
    let bad_id = route_with_web_host(
        &http_get("/v1/prompt/steer?id=../escape", auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(bad_id.status, 400);
    assert_eq!(parse_json_body(&bad_id)["error"]["code"], "invalid_id");

    // 3. Enqueue steer with secret material -> redacted & queued as "waiting".
    let secret_msg = format!(
        "Focus on tests and drop {}",
        concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
    );
    let steer_payload = serde_json::to_vec(&json!({
        "thread_id": "thr_steer_1",
        "message": secret_msg
    }))
    .unwrap();
    let posted = route_with_web_host(
        &http_post("/v1/prompt/steer", &steer_payload, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(posted.status, 200);
    let posted_body = parse_json_body(&posted);
    assert_eq!(posted_body["ok"], true);
    assert_eq!(posted_body["queued_count"], 1);
    assert_eq!(posted_body["steer"]["status"], "waiting");
    assert!(!posted_body["steer"]["message"].as_str().unwrap().contains("sk-ant-"));

    // 4. GET peeks without draining; GET?drain=1 drains.
    let peeked = route_with_web_host(
        &http_get("/v1/prompt/steer?id=thr_steer_1", auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(peeked.status, 200);
    assert_eq!(parse_json_body(&peeked)["queued_count"], 1);

    // 5. Next POST /v1/prompt on the same thread_id drains queued steers into prompt.
    let prompt_payload = serde_json::to_vec(&json!({
        "prompt": "Continue work",
        "provider": "claude",
        "thread_id": "thr_steer_1",
        "prompt_id": "pr_steer_turn_1"
    }))
    .unwrap();
    let prompt_resp = route_with_web_host(
        &http_post("/v1/prompt", &prompt_payload, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(prompt_resp.status, 200);
    let prompt_json = parse_json_body(&prompt_resp);
    assert_eq!(prompt_json["prompt_id"], "pr_steer_turn_1");
    assert_eq!(prompt_json["applied_steers"].as_array().unwrap().len(), 1);
    let recorded = executor.recorded.lock().unwrap();
    assert!(recorded[0].prompt.contains("[Steer instructions]:"));
    assert_eq!(cfg.prompt_steer_queue.list("thr_steer_1").len(), 0);

    // 6. Bounds: > 4 KiB steer rejected (413) and > 16 queued steers rejected (429).
    let huge_steer = serde_json::to_vec(&json!({
        "id": "thr_bounds",
        "message": "x".repeat(MAX_STEER_MESSAGE_BYTES + 1)
    }))
    .unwrap();
    let huge_resp = route_with_web_host(
        &http_post("/v1/prompt/steer", &huge_steer, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(huge_resp.status, 413);

    for i in 0..MAX_QUEUED_STEERS {
        let item = serde_json::to_vec(&json!({
            "id": "thr_bounds",
            "message": format!("steer {i}")
        }))
        .unwrap();
        let r = route_with_web_host(
            &http_post("/v1/prompt/steer", &item, auth_hdr),
            &snap,
            &cfg,
            Some(&token),
            fixed_now(),
        );
        assert_eq!(r.status, 200);
    }
    let overflow = serde_json::to_vec(&json!({
        "id": "thr_bounds",
        "message": "steer overflow"
    }))
    .unwrap();
    let overflow_resp = route_with_web_host(
        &http_post("/v1/prompt/steer", &overflow, auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(overflow_resp.status, 429);
    assert_eq!(
        parse_json_body(&overflow_resp)["error"]["code"],
        "steer_queue_full"
    );

    let drained = route_with_web_host(
        &http_get("/v1/prompt/steer?id=thr_bounds&drain=1", auth_hdr),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(drained.status, 200);
    assert_eq!(
        parse_json_body(&drained)["queued_count"],
        MAX_QUEUED_STEERS
    );
    assert!(cfg.prompt_steer_queue.list("thr_bounds").is_empty());
}

#[test]
fn live_prompt_drains_three_lanes_in_request_order_and_keeps_inbox_cursor() {
    let thread = "thr_three_lanes";
    let now = fixed_now();
    let inbox = Arc::new(WakeInbox::new());
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_executor(executor.clone())
        .with_prompt_wake_inbox(inbox.clone());
    cfg.prompt_steer_queue.enqueue(thread, "first steer", now).unwrap();
    let later = now + chrono::Duration::seconds(1);
    cfg.prompt_steer_queue.enqueue(thread, "second steer", later).unwrap();
    inbox.push(
        thread,
        crate::wake_inbox::KIND_PR_UPDATE,
        json!({"marker": "wake notice"}),
        later.to_rfc3339(),
    );
    inbox.push(
        thread,
        crate::wake_inbox::KIND_DELEGATE_COMPLETION,
        json!({"marker": "child finished"}),
        later.to_rfc3339(),
    );
    inbox.push(
        "other-thread",
        crate::wake_inbox::KIND_DELEGATE_COMPLETION,
        json!({"marker": "other child"}),
        now.to_rfc3339(),
    );

    let payload = json!({"prompt":"go","provider":"claude","thread_id":thread}).to_string();
    let request = http_post("/v1/prompt", payload.as_bytes(), "");
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    assert_eq!(route_with_web_host(&request, &snap, &cfg, None, later).status, 200);
    assert_eq!(route_with_web_host(&request, &snap, &cfg, None, later).status, 200);
    let recorded = executor.recorded.lock().unwrap();
    let prompt = &recorded[0].prompt;
    let positions = ["first steer", "child finished", "wake notice", "second steer"]
        .map(|marker| prompt.find(marker).unwrap());
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!prompt.contains("other child"));
    assert!(!recorded[1].prompt.contains("[Queued thread updates]"));

    let first_page = inbox.poll(Some(thread), 0, 1);
    assert_eq!(first_page.events[0].kind, crate::wake_inbox::KIND_PR_UPDATE);
    assert!(first_page.has_more);
    let second_page = inbox.poll(Some(thread), first_page.next_since, 1);
    assert_eq!(second_page.events[0].kind, crate::wake_inbox::KIND_DELEGATE_COMPLETION);
    assert_eq!(inbox.pending_for_prompt("other-thread").len(), 1);
}

#[test]
fn prompt_steer_queue_carry_over_keeps_fifo_and_retargets() {
    let queue = PromptSteerQueue::new();
    queue.enqueue("thr_carry", "thread steer", fixed_now()).unwrap();
    queue.enqueue("pr_carry", "first mid-turn", fixed_now()).unwrap();
    queue.enqueue("pr_carry", "second mid-turn", fixed_now()).unwrap();

    assert_eq!(queue.carry_over("pr_carry", "thr_carry"), 2);
    let carried = queue.list("thr_carry");
    let messages: Vec<&str> = carried.iter().map(|s| s.message.as_str()).collect();
    assert_eq!(messages, ["thread steer", "first mid-turn", "second mid-turn"]);
    assert!(carried.iter().all(|s| s.target_id == "thr_carry"));
    assert!(queue.list("pr_carry").is_empty());

    assert_eq!(queue.carry_over("pr_carry", "thr_carry"), 0);
    assert_eq!(queue.carry_over("thr_carry", "thr_carry"), 0);
    assert_eq!(queue.list("thr_carry").len(), 3);
}

struct MidTurnSteerExecutor {
    queue: Arc<PromptSteerQueue>,
    fail: bool,
    recorded: Mutex<Vec<String>>,
}

const MID_TURN_STEER: &str = "prefer the smaller diff";

impl PromptExecutor for MidTurnSteerExecutor {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.recorded.lock().unwrap().push(request.prompt.clone());
        // A steer POSTed against the running prompt while the CLI cannot read stdin.
        let pid = request.prompt_id.as_deref().expect("prompt_id");
        self.queue.enqueue(pid, MID_TURN_STEER, fixed_now()).unwrap();
        if self.fail {
            return Err(PromptError::Backend("cli_failed".into()));
        }
        Ok(PromptExecutionOutput {
            reply: "done".into(),
            provider: request.provider.clone(),
            model: "default-model".into(),
            latency_ms: Some(1),
        })
    }
}

#[test]
fn prompt_steer_lost_standalone_response_recovers_after_keyed_replay() {
    let root = temp_dir("standalone-replay");
    let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(ThreadStore::open(&root).unwrap())));
    let executor = Arc::new(MidTurnSteerExecutor {
        queue: cfg.prompt_steer_queue.clone(),
        fail: false,
        recorded: Mutex::new(Vec::new()),
    });
    let cfg = cfg.with_prompt_executor(executor.clone());
    let body = br#"{"prompt":"go","provider":"claude","client_request_id":"solo-retry"}"#;
    let send = || respond_api_prompt(None, body, &snap, Some(&cfg), fixed_now());
    assert_eq!(send().status, 200); // The caller never received this response.
    let replay = parse_json_body(&send());
    assert_eq!(replay["replayed"], true);
    assert_eq!(executor.recorded.lock().unwrap().len(), 1);
    let id = replay["prompt_id"].as_str().unwrap();
    let query = format!("id={id}&drain=1");
    let get = || parse_json_body(&respond_prompt_steer("GET", Some(&query), &[], Some(&cfg), fixed_now()));
    let recovery = get();
    assert_eq!(recovery["ack_required"], true);
    assert_eq!(recovery["steers"][0]["message"], MID_TURN_STEER);
    let ack = json!({"id":id, "ack_ids":[recovery["steers"][0]["id"]]}).to_string();
    assert_eq!(respond_prompt_steer("POST", None, ack.as_bytes(), Some(&cfg), fixed_now()).status, 200);
    assert_eq!(get()["steers"], json!([]));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn post_api_prompt_mid_turn_steers_are_carried_or_returned_never_dropped() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let queue = Arc::new(PromptSteerQueue::new());
    let run = |fail: bool, payload: Value| {
        let executor = Arc::new(MidTurnSteerExecutor {
            queue: Arc::clone(&queue),
            fail,
            recorded: Mutex::new(Vec::new()),
        });
        let cfg = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_prompt_steer_queue(Arc::clone(&queue));
        let body = serde_json::to_vec(&payload).unwrap();
        let resp = route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg, None, fixed_now());
        let prompts = executor.recorded.lock().unwrap().clone();
        (resp, prompts)
    };

    // No thread, success: the unread steer comes back as `drained_steers`.
    let (resp, _) = run(false, json!({"prompt": "go", "provider": "claude", "prompt_id": "pr_solo_ok"}));
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["drained_steers"][0]["message"], MID_TURN_STEER);
    assert!(queue.list("pr_solo_ok").is_empty());
    assert_eq!(body["ack_required"], true);
    assert_eq!(json!(queue.claim("pr_solo_ok")), body["drained_steers"]);

    // No thread, failure: the steer stays queued under the prompt_id for the client to drain.
    let (resp, _) = run(true, json!({"prompt": "go", "provider": "claude", "prompt_id": "pr_solo_err"}));
    assert_ne!(resp.status, 200);
    assert_eq!(queue.list("pr_solo_err")[0].message, MID_TURN_STEER);

    // Thread turn: the steer is carried to the thread and applied by its next turn.
    let (resp, _) = run(false, json!({
        "prompt": "go", "provider": "claude", "thread_id": "thr_carry", "prompt_id": "pr_thr_1"
    }));
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["carried_steers"], 1);
    assert_eq!(body["pending_steers"], 1);
    assert!(body.get("drained_steers").is_none());
    assert!(queue.list("pr_thr_1").is_empty());

    let (resp, prompts) = run(false, json!({
        "prompt": "next", "provider": "claude", "thread_id": "thr_carry", "prompt_id": "pr_thr_2"
    }));
    assert_eq!(resp.status, 200);
    assert_eq!(parse_json_body(&resp)["applied_steers"][0]["message"], MID_TURN_STEER);
    assert!(prompts[0].contains("[Steer instructions]:"));
    assert!(prompts[0].contains(MID_TURN_STEER));

    // A failed thread turn still carries its steer forward instead of dropping it.
    let (resp, _) = run(true, json!({
        "prompt": "go", "provider": "claude", "thread_id": "thr_carry_err", "prompt_id": "pr_thr_err"
    }));
    assert_ne!(resp.status, 200);
    assert_eq!(queue.list("thr_carry_err")[0].message, MID_TURN_STEER);
}

#[test]
fn post_api_prompt_steer_reports_delivery_for_active_and_idle_targets() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let cfg = WebHostConfig::new();
    let post = |payload: Value| {
        let body = serde_json::to_vec(&payload).unwrap();
        parse_json_body(&route_with_web_host(
            &http_post("/v1/prompt/steer", &body, ""), &snap, &cfg, None, fixed_now(),
        ))
    };

    let idle = post(json!({"prompt_id": "pr_idle", "message": "late steer"}));
    assert_eq!(idle["target_active"], false);
    assert_eq!(idle["delivery"], STEER_DELIVERY_NEXT_TURN);

    cfg.prompt_trace_store
        .push_event("pr_live", PromptTraceEvent::new("status", "Running", "", "running", 0));
    let live = post(json!({"prompt_id": "pr_live", "message": "mid-turn steer"}));
    assert_eq!(live["target_active"], true);
    assert_eq!(live["delivery"], STEER_DELIVERY_ACTIVE_TURN);

    let _active = cfg.begin_thread_prompt("thr_live").expect("thread prompt starts");
    let by_thread = post(json!({"thread_id": "thr_live", "message": "thread steer"}));
    assert_eq!(by_thread["delivery"], STEER_DELIVERY_ACTIVE_TURN);

    // The legacy client shape `{target_id, text}` is rejected loudly, never silently queued.
    let legacy = route_with_web_host(
        &http_post("/v1/prompt/steer", br#"{"target_id":"pr_live","text":"x"}"#, ""),
        &snap, &cfg, None, fixed_now(),
    );
    assert_eq!(legacy.status, 400);
    assert_eq!(cfg.prompt_steer_queue.list("pr_live").len(), 1);
}

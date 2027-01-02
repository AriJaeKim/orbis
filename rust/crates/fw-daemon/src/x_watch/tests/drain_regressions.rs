use super::*;

#[test]
fn drain_reconciles_crash_window_persisted_assistant_reply_without_duplicate_turn() {
    let tmp = TempDir::new("fw-xwatch-crash-window");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![
            ("dextune", "id-1".into(), "First post", "https://x.com/dextune/status/101".into()),
            ("dextune", "id-2".into(), "Second post", "https://x.com/dextune/status/102".into()),
        ],
    );
    let pending_seqs: Vec<u64> = inbox
        .pending_account_watch_for_thread_fresh(DEFAULT_TARGET_THREAD)
        .unwrap()
        .into_iter()
        .map(|ev| ev.sequence)
        .collect();
    assert_eq!(pending_seqs, vec![1, 2]);

    // Simulate a crash after the assistant reply persisted with consumed wake sequences,
    // while `account-wake-events.json` still has `applied_to_prompt: false`.
    store
        .lock()
        .unwrap()
        .append_message_with_metadata(
            DEFAULT_TARGET_THREAD,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "already triaged before crash".into(),
                finish_reason: None,
                partial: false,
            },
            Some(json!({
                "provider": "agy",
                "model": "gemini-4-neon",
                APPLIED_WAKE_SEQUENCES_META_KEY: pending_seqs,
            })),
            now(),
        )
        .unwrap();

    // Restart: reopen inbox from disk and run the drainer.
    let reopened = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    assert_eq!(reopened.pending_account_watch_threads().len(), 1);
    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &reopened, exec.clone());
    let drainer = AccountWatchDrainer::new();

    let outcome = drainer.drain_thread_sync(
        DEFAULT_TARGET_THREAD,
        &store,
        &reopened,
        &ctx,
        Instant::now(),
    );
    assert_eq!(outcome, DrainOutcome::NothingPending);
    assert!(exec.calls().is_empty(), "must not execute a duplicate turn");
    assert_eq!(
        store.lock().unwrap().get_thread(DEFAULT_TARGET_THREAD).unwrap().messages.len(),
        1
    );
    assert!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_threads()
            .is_empty(),
        "reconciliation must durably acknowledge persisted wake sequences"
    );
}

#[test]
fn drain_defers_to_queued_and_in_flight_held_recovery_prompts() {
    let tmp = TempDir::new("fw-xwatch-held-prompt");
    let store = ThreadStore::open(tmp.path()).unwrap();
    let svc = Arc::new(SessionService::for_daemon(store, None, false, None));
    create_thread(&svc.thread_store(), "thr-held", "codex", "gpt-6.3-astra");

    let exec = RecordingExecutor::scripted(vec![
        Err(PromptError::QuotaExhausted("quota_exhausted".into())),
        Ok("recovered interactive reply".into()),
        Ok("drained after recovery".into()),
    ]);
    let web = WebHostConfig::new()
        .with_usage_limit_recovery()
        .with_prompt_executor(exec.clone())
        .with_prompt_threads(svc.thread_store())
        .with_prompt_wake_inbox(svc.wake_inbox());

    let reset_at = now() + chrono::Duration::minutes(10);
    let exhausted_status = json!({
        "meters": {
            "codex": {
                "ok": true,
                "enabled": true,
                "available": true,
                "auth_ok": true,
                "as_of": now().timestamp(),
                "five_hour": {"pct": 100, "resets_at_epoch": reset_at.timestamp()},
            }
        }
    });
    let providers = json!({"codex": {"enabled": true, "models": ["gpt-6.3-astra"]}});
    let exhausted_snap = Snapshot {
        status: &exhausted_status.clone().into(),
        providers: &providers,
    };

    // Interactive prompt hits QuotaExhausted and arms `held_prompts["thr-held"]`.
    let interactive_body = serde_json::to_vec(&json!({
        "thread_id": "thr-held",
        "prompt": "finish interactive task",
        "record_in_thread": true
    }))
    .unwrap();
    let first = respond_api_prompt_with_all_stores(
        None,
        &interactive_body,
        &exhausted_snap,
        Some(&web),
        None,
        None,
        None,
        None,
        now(),
    );
    assert_eq!(first.status, 503);
    assert!(web.has_held_prompt("thr-held"));

    push_items(
        &svc.wake_inbox(),
        "thr-held",
        vec![("dextune", "id-held-1".into(), "Watched post", "https://x.com/dextune/status/501".into())],
    );

    // Order 1: held prompt is queued before drain ticks.
    let server = LoopbackServer::bind(0, None).unwrap().with_web_host(web.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();
    assert!(!server.tick_account_watch_drain(&drainer, &exhausted_snap, &svc, None, now()));
    let drain_ctx = DrainContext {
        delegation: None,
        web: web
            .clone()
            .for_account_watch()
            .with_prompt_threads(svc.thread_store())
            .with_prompt_wake_inbox(svc.wake_inbox()),
        fw_dir: None,
        auto_policy: None,
        provider_eval: None,
        status: exhausted_status.into(),
        providers: providers.clone(),
        now: now(),
    };
    assert_eq!(
        drainer.drain_thread_sync("thr-held", &svc.thread_store(), &svc.wake_inbox(), &drain_ctx, t0),
        DrainOutcome::Busy
    );
    assert_eq!(exec.calls().len(), 1);
    assert!(web.has_held_prompt("thr-held"));

    // Order 2: recovery is in-flight (`take_due_prompt` already claimed it) when drain ticks.
    let after_reset = reset_at + chrono::Duration::minutes(1);
    let recovered_status = json!({
        "meters": {
            "codex": {"enabled": true, "available": true, "auth_ok": true, "pct": 10.0}
        }
    });
    let recovered_snap = Snapshot {
        status: &recovered_status.clone().into(),
        providers: &providers,
    };
    let (dequeued, prompt_lock) = web
        .take_due_prompt(&svc.thread_store(), &recovered_status, after_reset)
        .expect("due held prompt claimed for recovery");
    assert!(!server.tick_account_watch_drain(&drainer, &recovered_snap, &svc, None, after_reset));
    // Even if `.prompt.lock` is momentarily not held (e.g. 409 requeue window),
    // the in-flight reservation in `held_prompts` still blocks background drain.
    drop(prompt_lock);
    assert_eq!(
        drainer.drain_thread_sync(
            "thr-held",
            &svc.thread_store(),
            &svc.wake_inbox(),
            &drain_ctx,
            t0 + Duration::from_secs(60),
        ),
        DrainOutcome::Busy
    );
    assert_eq!(exec.calls().len(), 1);

    // Recovery finishes cleanly without `recovery_superseded` and clears the hold.
    dequeued.resume_with_lock(&recovered_snap, &web, after_reset, None);
    assert!(!web.has_held_prompt("thr-held"));
    let messages = svc.thread_store().lock().unwrap().get_thread("thr-held").unwrap().messages;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].content, "recovered interactive reply");

    // Once recovery clears the hold, subsequent account watch wakes drain normally.
    push_items(
        &svc.wake_inbox(),
        "thr-held",
        vec![("dextune", "id-held-2".into(), "After recovery", "https://x.com/dextune/status/502".into())],
    );
    let recovered_ctx = DrainContext {
        status: recovered_status.into(),
        now: after_reset,
        ..drain_ctx
    };
    let drained = drainer.drain_thread_sync(
        "thr-held",
        &svc.thread_store(),
        &svc.wake_inbox(),
        &recovered_ctx,
        t0 + Duration::from_secs(120),
    );
    assert_eq!(drained, DrainOutcome::Delivered { remaining: 0 });
    assert_eq!(exec.calls().len(), 3);
}

#[test]
fn drain_and_interactive_prompt_fail_closed_on_claude_when_ml_indicator_is_past_640_bytes() {
    let tmp = TempDir::new("fw-xwatch-ml-past-640");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, "claude-long-ml", "claude", "claude-sonnet-5-5");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());

    let long_url = format!("https://example.com/posts/{}", "u".repeat(380));
    let long_id = format!("item-{}", "i".repeat(300));
    let ml_title = "DeepSeek Qwen local LLM quantization and vector embeddings";
    let payload = json!({
        "source": "x_watch",
        "account": "dextune",
        "source_kind": "x_post",
        "id": long_id,
        "title": ml_title,
        "url": long_url,
    });
    let formatted = format_account_watch_wake_notice(&payload).unwrap();
    assert!(
        formatted.find("title=").unwrap() > 640,
        "ML indicator must sit strictly past the 640-byte notice truncation boundary"
    );
    push_items(
        &inbox,
        "claude-long-ml",
        vec![("dextune", long_id, ml_title, long_url)],
    );

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();

    // Background drain must fail closed without recording or consuming the event.
    let blocked = drainer.drain_thread_sync("claude-long-ml", &store, &inbox, &ctx, Instant::now());
    assert_eq!(blocked, DrainOutcome::Blocked("claude_ml_context_excluded".into()));
    assert!(exec.calls().is_empty());
    assert!(store.lock().unwrap().get_thread("claude-long-ml").unwrap().messages.is_empty());
    assert_eq!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_for_thread_fresh("claude-long-ml")
            .unwrap()
            .len(),
        1
    );

    // Interactive prompt consumption (both recorded and passive-logged) must also fail closed.
    let interactive_cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_prompt_threads(Arc::clone(&store))
        .with_prompt_wake_inbox(Arc::clone(&inbox));
    let snap = Snapshot {
        status: &ctx.status,
        providers: &ctx.providers,
    };
    for (record_in_thread, log_in_thread) in [(true, false), (false, true)] {
        let body = serde_json::to_vec(&json!({
            "thread_id": "claude-long-ml",
            "provider": "claude",
            "model": "claude-sonnet-5-5",
            "prompt": "Check queued updates",
            "record_in_thread": record_in_thread,
            "log_in_thread": log_in_thread,
        }))
        .unwrap();
        let resp = respond_api_prompt_with_all_stores(
            None,
            &body,
            &snap,
            Some(&interactive_cfg),
            None,
            None,
            None,
            None,
            now(),
        );
        assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(parsed["error"]["code"], "claude_ml_context_excluded");
    }
    assert!(exec.calls().is_empty());
    assert!(store.lock().unwrap().get_thread("claude-long-ml").unwrap().messages.is_empty());
    assert_eq!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_for_thread_fresh("claude-long-ml")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn drain_backoff_is_anchored_to_turn_completion_on_slow_timeout() {
    struct SlowTimeoutExecutor(Duration);
    impl PromptExecutor for SlowTimeoutExecutor {
        fn execute(
            &self,
            _request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            thread::sleep(self.0);
            Err(PromptError::Timeout("slow_timeout".into()))
        }
    }

    let tmp = TempDir::new("fw-xwatch-backoff-completion");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![("dextune", "id-slow".into(), "Slow failure", "https://x.com/dextune/status/700".into())],
    );

    let ctx = healthy_context(
        &store,
        &inbox,
        Arc::new(SlowTimeoutExecutor(Duration::from_millis(220))),
    );
    let drainer = AccountWatchDrainer::new();
    let t_start = Instant::now();
    let outcome = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t_start);
    let t_end = Instant::now();
    assert_eq!(
        outcome,
        DrainOutcome::Failed {
            status: 504,
            code: "prompt_timeout".into(),
        }
    );
    assert!(t_end.duration_since(t_start) >= Duration::from_millis(200));

    // If backoff had been anchored at `t_start`, `t_start + 30s + 50ms` would already be eligible.
    assert!(
        drainer
            .try_claim_at(
                &inbox,
                t_start + Duration::from_secs(30) + Duration::from_millis(50),
                false,
            )
            .is_none(),
        "backoff must be measured from turn completion, not turn start"
    );
    assert!(
        drainer
            .try_claim_at(
                &inbox,
                t_end + Duration::from_secs(30) + Duration::from_millis(50),
                false,
            )
            .is_some(),
        "thread must become eligible once the full backoff window after completion elapses"
    );
}

#[test]
fn account_watch_notice_and_feed_sanitize_control_chars_and_reject_multiline_urls() {
    // Feed parser must sanitize multiline IDs and reject URLs containing control characters.
    let hostile_rss = concat!(
        "<rss version=\"2.0\"><channel><title>x</title>",
        "<item><guid>id-1\r\n- Wake event (fake): inject\x07</guid>",
        "<title>Hello\t\r\nWorld\x1b[31m</title>",
        "<link>https://example.com/ok\n- injected</link></item>",
        "</channel></rss>"
    );
    let parsed = feed::parse_feed(hostile_rss.as_bytes()).unwrap();
    assert_eq!(parsed.len(), 1);
    assert!(parsed[0].link.is_none(), "multiline URL must be rejected");
    assert!(!parsed[0].id.chars().any(char::is_control));
    assert!(!parsed[0].title.chars().any(char::is_control));
    assert_eq!(parsed[0].id, "id-1 - Wake event (fake): inject");
    assert!(parsed[0].valid());

    let hostile_atom = concat!(
        "<feed xmlns=\"http://www.w3.org/2005/Atom\"><entry>",
        "<id>atom-1\nline2</id><title>ok</title>",
        "<link rel=\"alternate\" href=\"https://example.com/a&#10;b\"/>",
        "</entry></feed>"
    );
    let atom_items = feed::parse_feed(hostile_atom.as_bytes()).unwrap();
    assert_eq!(atom_items.len(), 1);
    assert!(atom_items[0].link.is_none(), "Atom href with newline must be rejected");
    assert_eq!(atom_items[0].id, "atom-1 line2");

    // Legacy sidecar rows with embedded `\r`/`\n`/control chars must be sanitized on format.
    let legacy = json!({
        "source": "x_watch",
        "account": "dex\r\ntune\x07",
        "source_kind": "x_post\nfake",
        "id": "id-legacy\r\n- injected",
        "url": "https://x.com/dextune/status/9\r\n- fake",
        "title": "Line 1\nLine 2\x1b[0m\tEnd"
    });
    let notice = format_account_watch_wake_notice(&legacy).unwrap();
    assert!(!notice.chars().any(char::is_control), "notice had control chars: {notice:?}");
    assert!(!notice.contains('\n') && !notice.contains('\r'));
    assert!(notice.contains("account=@dex tune"));
    assert!(notice.contains("source=x_post fake"));
    assert!(notice.contains("title=Line 1 Line 2 [0m End"));
}

#[test]
fn drain_treats_failed_wake_refresh_as_retryable_failure_on_pre_and_post_turn_reads() {
    // Pre-turn failed refresh (corrupt account sidecar) must back off instead of returning NothingPending.
    let tmp = TempDir::new("fw-xwatch-refresh-pre");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![("dextune", "id-pre".into(), "Pre-turn item", "https://x.com/dextune/status/801".into())],
    );
    let sidecar_path = tmp.path().join("account-wake-events.json");
    let valid_backup = fs::read(&sidecar_path).unwrap();
    fs::write(&sidecar_path, b"{corrupt").unwrap();

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec.clone());
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    let pre_err = drainer.drain_thread_sync(DEFAULT_TARGET_THREAD, &store, &inbox, &ctx, t0);
    assert_eq!(
        pre_err,
        DrainOutcome::Failed {
            status: 503,
            code: "account_wake_refresh_failed".into(),
        }
    );
    assert!(exec.calls().is_empty());

    // Restore valid sidecar: backoff from the failed pre-turn refresh must still suppress immediate claim.
    fs::write(&sidecar_path, &valid_backup).unwrap();
    let restored = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    assert!(drainer.try_claim_at(&restored, t0 + Duration::from_secs(10), false).is_none());
    assert!(drainer.try_claim_at(&restored, t0 + Duration::from_secs(31), false).is_some());

    // Post-turn failed refresh (corrupt sidecar mid-turn before ack) must NOT report Delivered { remaining: 0 }.
    struct CorruptSidecarMidTurn(PathBuf);
    impl PromptExecutor for CorruptSidecarMidTurn {
        fn execute(
            &self,
            request: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            fs::write(&self.0, b"{corrupt-mid-turn").unwrap();
            Ok(PromptExecutionOutput {
                reply: "triaged".into(),
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_default(),
                latency_ms: Some(1),
            })
        }
    }

    let tmp2 = TempDir::new("fw-xwatch-refresh-post");
    let store2 = Arc::new(Mutex::new(ThreadStore::open(tmp2.path()).unwrap()));
    create_thread(&store2, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox2 = Arc::new(WakeInbox::open(tmp2.path()).unwrap());
    push_items(
        &inbox2,
        DEFAULT_TARGET_THREAD,
        vec![("dextune", "id-post".into(), "Post-turn item", "https://x.com/dextune/status/802".into())],
    );
    let sidecar2 = tmp2.path().join("account-wake-events.json");
    let backup2 = fs::read(&sidecar2).unwrap();
    let ctx2 = healthy_context(&store2, &inbox2, Arc::new(CorruptSidecarMidTurn(sidecar2.clone())));
    let drainer2 = AccountWatchDrainer::new();
    let t1 = Instant::now();
    let post_err = drainer2.drain_thread_sync(DEFAULT_TARGET_THREAD, &store2, &inbox2, &ctx2, t1);
    assert_eq!(
        post_err,
        DrainOutcome::Failed {
            status: 503,
            code: "account_wake_refresh_failed".into(),
        }
    );
    fs::write(&sidecar2, &backup2).unwrap();
    let restored2 = Arc::new(WakeInbox::open(tmp2.path()).unwrap());
    assert!(drainer2.try_claim_at(&restored2, t1 + Duration::from_secs(10), false).is_none());
}

#[test]
fn drain_skips_busy_head_of_line_thread_and_claims_idle_thread_next_tick() {
    let tmp = TempDir::new("fw-xwatch-hol-starvation");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    let peer_store = ThreadStore::open(tmp.path()).unwrap();
    create_thread(&store, "thread-a", "agy", "gemini-4-neon");
    create_thread(&store, "thread-b", "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        "thread-a",
        vec![("dextune", "id-a".into(), "Older item on busy thread A", "https://x.com/dextune/status/901".into())],
    );
    push_items(
        &inbox,
        "thread-b",
        vec![("dextune", "id-b".into(), "Newer item on idle thread B", "https://x.com/dextune/status/902".into())],
    );

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec);
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    // Hold `.prompt.lock` on thread A so it is busy across both ticks.
    let lock_a = peer_store
        .try_lock_thread_prompt("thread-a")
        .unwrap()
        .expect("acquire prompt lock on thread A");

    // Tick 1: claims oldest pending thread A and records busy backoff > DRAIN_TICK_INTERVAL.
    let (first_claim, first_guard) = drainer.try_claim_at(&inbox, t0, true).unwrap();
    assert_eq!(first_claim.thread_id, "thread-a");
    assert_eq!(
        drainer.drain_thread_sync("thread-a", &store, &inbox, &ctx, t0),
        DrainOutcome::Busy
    );
    drop(first_guard);

    // Tick 2 (15s later): thread A is still in busy backoff, so idle thread B MUST be claimed.
    let t1 = t0 + DRAIN_TICK_INTERVAL;
    let (second_claim, second_guard) = drainer
        .try_claim_at(&inbox, t1, true)
        .expect("idle thread B must be claimed on the next tick");
    assert_eq!(second_claim.thread_id, "thread-b");
    assert_eq!(
        drainer.drain_thread_sync("thread-b", &store, &inbox, &ctx, t1),
        DrainOutcome::Delivered { remaining: 0 }
    );
    drop(second_guard);

    // Once thread A releases `.prompt.lock` and busy backoff elapses, thread A drains too.
    drop(lock_a);
    let t2 = t0 + Duration::from_secs(31);
    let (third_claim, third_guard) = drainer
        .try_claim_at(&inbox, t2, true)
        .expect("thread A must become eligible after busy backoff expires");
    assert_eq!(third_claim.thread_id, "thread-a");
    assert_eq!(
        drainer.drain_thread_sync("thread-a", &store, &inbox, &ctx, t2),
        DrainOutcome::Delivered { remaining: 0 }
    );
    drop(third_guard);
    assert!(inbox.pending_account_watch_threads().is_empty());
}

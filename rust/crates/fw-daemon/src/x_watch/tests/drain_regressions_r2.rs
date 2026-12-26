use super::*;

#[test]
fn interactive_admission_fails_closed_when_reconciliation_ack_persistence_fails() {
    let tmp = TempDir::new("fw-xwatch-interactive-reconcile-fail");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, DEFAULT_TARGET_THREAD, "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![(
            "dextune",
            "id-reconcile-1".into(),
            "Already applied before crash",
            "https://x.com/dextune/status/911".into(),
        )],
    );
    let seqs: Vec<u64> = inbox
        .pending_account_watch_for_thread_fresh(DEFAULT_TARGET_THREAD)
        .unwrap()
        .into_iter()
        .map(|ev| ev.sequence)
        .collect();
    assert_eq!(seqs, vec![1]);

    // Simulate a crash after the assistant reply persisted `applied_wake_sequences`,
    // while `account-wake-events.json` still has `applied_to_prompt: false`.
    store
        .lock()
        .unwrap()
        .append_message_with_metadata(
            DEFAULT_TARGET_THREAD,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "already handled before crash".into(),
                finish_reason: None,
                partial: false,
            },
            Some(json!({
                "provider": "agy",
                "model": "gemini-4-neon",
                APPLIED_WAKE_SEQUENCES_META_KEY: seqs,
            })),
            now(),
        )
        .unwrap();

    // Corrupt `completion-outbox.json` so reconciliation ack persistence fails.
    let outbox_path = tmp.path().join("completion-outbox.json");
    let backup = fs::read(&outbox_path).unwrap();
    fs::write(&outbox_path, b"{corrupt-outbox").unwrap();

    let exec = RecordingExecutor::always_ok();
    let cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_prompt_threads(Arc::clone(&store))
        .with_prompt_wake_inbox(Arc::clone(&inbox));
    let status = json!({
        "meters": {
            "antigravity": {"enabled": true, "available": true, "auth_ok": true},
        }
    });
    let providers = json!({"antigravity": {"enabled": true}});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let body = serde_json::to_vec(&json!({
        "thread_id": DEFAULT_TARGET_THREAD,
        "prompt": "follow up interactive turn",
        "record_in_thread": true,
    }))
    .unwrap();

    // Interactive admission MUST fail closed (503) instead of redelivering seq 1.
    let failed = respond_api_prompt_with_all_stores(
        None,
        &body,
        &snap,
        Some(&cfg),
        None,
        None,
        None,
        None,
        now(),
    );
    assert!(
        matches!(failed.status, 500 | 503),
        "expected fail-closed 500/503, got {}: {}",
        failed.status,
        String::from_utf8_lossy(&failed.body)
    );
    assert!(
        exec.calls().is_empty(),
        "must not execute or redeliver already-applied wake"
    );
    assert_eq!(
        store
            .lock()
            .unwrap()
            .get_thread(DEFAULT_TARGET_THREAD)
            .unwrap()
            .messages
            .len(),
        1
    );

    // Once outbox storage recovers, interactive reconciliation succeeds durably without redelivery.
    fs::write(&outbox_path, &backup).unwrap();
    let ok = respond_api_prompt_with_all_stores(
        None,
        &body,
        &snap,
        Some(&cfg),
        None,
        None,
        None,
        None,
        now(),
    );
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        !calls[0].prompt.contains("Already applied before crash"),
        "reconciled wake must not be redelivered: {}",
        calls[0].prompt
    );
    assert!(
        WakeInbox::open(tmp.path())
            .unwrap()
            .pending_account_watch_threads()
            .is_empty()
    );
}

#[test]
fn drain_claim_and_thread_read_failure_maintain_acyclic_lock_order() {
    let tmp = TempDir::new("fw-xwatch-lock-order");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, "corrupt-thread", "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());
    push_items(
        &inbox,
        "corrupt-thread",
        vec![(
            "dextune",
            "id-lock-order".into(),
            "Lock order check",
            "https://x.com/dextune/status/921".into(),
        )],
    );

    let drainer = AccountWatchDrainer::new();
    // Claim must evaluate caller `eligible` (which acquires `held_prompts`) WITHOUT holding `drainer.state`.
    let eligible_checked = std::sync::atomic::AtomicBool::new(false);
    let claimed = drainer.try_claim_at_matching(&inbox, Instant::now(), false, |_| {
        eligible_checked.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            drainer.is_state_unlocked(),
            "drainer state mutex must not be held while evaluating external eligibility"
        );
        true
    });
    assert!(eligible_checked.load(std::sync::atomic::Ordering::SeqCst));
    drop(claimed);

    // Corrupt persisted thread JSON so `ThreadStore::get_thread` returns an error (not NotFound),
    // exercising the failure path where `ThreadStore` guard must be released BEFORE `record_backoff`.
    let thread_file = tmp
        .path()
        .join("sessions")
        .join("threads")
        .join("corrupt-thread.json");
    assert!(
        thread_file.exists(),
        "expected persisted thread file at {}",
        thread_file.display()
    );
    fs::write(&thread_file, b"{corrupt-thread-json").unwrap();

    let exec = RecordingExecutor::always_ok();
    let web = WebHostConfig::new()
        .with_usage_limit_recovery()
        .for_account_watch()
        .with_prompt_executor(exec)
        .with_prompt_threads(Arc::clone(&store))
        .with_prompt_wake_inbox(Arc::clone(&inbox));
    let ctx = DrainContext {
        delegation: None,
        web: web.clone(),
        fw_dir: None,
        auto_policy: None,
        provider_eval: None,
        status: json!({"meters": {"antigravity": {"enabled": true, "available": true, "auth_ok": true}}}),
        providers: json!({"antigravity": {"enabled": true}}),
        now: now(),
    };

    let t0 = Instant::now();
    let outcome = drainer.drain_thread_sync("corrupt-thread", &store, &inbox, &ctx, t0);
    assert_eq!(
        outcome,
        DrainOutcome::Failed {
            status: 500,
            code: "thread_read_failed".into(),
        }
    );
    assert!(
        drainer
            .try_claim_at(&inbox, t0 + Duration::from_secs(10), false)
            .is_none(),
        "thread_read_failed must record backoff"
    );

    // Concurrent contention across `held_prompts -> ThreadStore`, `eligible -> held_prompts`,
    // and `drain_thread_sync` error-backoff paths must complete without deadlock.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let b_worker = Arc::clone(&barrier);
    let d_worker = Arc::clone(&drainer);
    let s_worker = Arc::clone(&store);
    let i_worker = Arc::clone(&inbox);
    let w_worker = web.clone();
    let worker = thread::spawn(move || {
        b_worker.wait();
        for i in 0..40_u64 {
            let _ = w_worker.try_lock_thread_prompt_for_drain(&s_worker, "corrupt-thread");
            let _ = d_worker.try_claim_at_matching(
                &i_worker,
                t0 + Duration::from_secs(400 + i),
                false,
                |tid| !w_worker.has_held_prompt(tid),
            );
        }
    });
    barrier.wait();
    for i in 0..40_u64 {
        let _ = drainer.drain_thread_sync(
            "corrupt-thread",
            &store,
            &inbox,
            &ctx,
            t0 + Duration::from_secs(400 + i),
        );
    }
    worker.join().expect("lock-order contention must not deadlock");
}

#[test]
fn drain_round_robin_prevents_multi_thread_busy_starvation() {
    let tmp = TempDir::new("fw-xwatch-multi-busy-starvation");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    let peer_store = ThreadStore::open(tmp.path()).unwrap();
    create_thread(&store, "thread-a", "agy", "gemini-4-neon");
    create_thread(&store, "thread-b", "agy", "gemini-4-neon");
    create_thread(&store, "thread-c", "agy", "gemini-4-neon");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());

    push_items(
        &inbox,
        "thread-a",
        vec![("dextune", "id-a".into(), "Older busy A", "https://x.com/dextune/status/931".into())],
    );
    push_items(
        &inbox,
        "thread-b",
        vec![("dextune", "id-b".into(), "Older busy B", "https://x.com/dextune/status/932".into())],
    );
    push_items(
        &inbox,
        "thread-c",
        vec![("dextune", "id-c1".into(), "Idle C wave 1", "https://x.com/dextune/status/933".into())],
    );

    let exec = RecordingExecutor::always_ok();
    let ctx = healthy_context(&store, &inbox, exec);
    let drainer = AccountWatchDrainer::new();
    let t0 = Instant::now();

    // Hold `.prompt.lock` continuously on BOTH older threads A and B.
    let _lock_a = peer_store
        .try_lock_thread_prompt("thread-a")
        .unwrap()
        .expect("lock thread A");
    let _lock_b = peer_store
        .try_lock_thread_prompt("thread-b")
        .unwrap()
        .expect("lock thread B");

    // Tick 1 (t=0s): claims thread A -> Busy (backoff until t=30s).
    let (c1, g1) = drainer.try_claim_at(&inbox, t0, true).unwrap();
    assert_eq!(c1.thread_id, "thread-a");
    assert_eq!(
        drainer.drain_thread_sync("thread-a", &store, &inbox, &ctx, t0),
        DrainOutcome::Busy
    );
    drop(g1);

    // Tick 2 (t=15s): claims thread B -> Busy (backoff until t=45s).
    let t1 = t0 + DRAIN_TICK_INTERVAL;
    let (c2, g2) = drainer.try_claim_at(&inbox, t1, true).unwrap();
    assert_eq!(c2.thread_id, "thread-b");
    assert_eq!(
        drainer.drain_thread_sync("thread-b", &store, &inbox, &ctx, t1),
        DrainOutcome::Busy
    );
    drop(g2);

    // Tick 3 (t=30s): thread A's 30s busy backoff has expired, yet round-robin MUST
    // claim idle thread C instead of oscillating A -> B -> A -> B indefinitely.
    let t2 = t0 + DRAIN_TICK_INTERVAL * 2;
    let (c3, g3) = drainer
        .try_claim_at(&inbox, t2, true)
        .expect("idle thread C must be claimed on tick 3 without starving");
    assert_eq!(c3.thread_id, "thread-c");
    assert_eq!(
        drainer.drain_thread_sync("thread-c", &store, &inbox, &ctx, t2),
        DrainOutcome::Delivered { remaining: 0 }
    );
    drop(g3);

    // Wave 2: push a new item onto thread C while A and B remain busy.
    // Round-robin cycles A -> B -> C rather than oscillating A <-> B indefinitely.
    push_items(
        &inbox,
        "thread-c",
        vec![("dextune", "id-c2".into(), "Idle C wave 2", "https://x.com/dextune/status/934".into())],
    );
    let mut wave2_order = Vec::new();
    for step in 3..=5_u32 {
        let tick_now = t0 + DRAIN_TICK_INTERVAL * step;
        let (claimed, guard) = drainer
            .try_claim_at(&inbox, tick_now, true)
            .expect("each round-robin tick must claim a pending thread");
        wave2_order.push(claimed.thread_id.clone());
        let expected = if claimed.thread_id == "thread-c" {
            DrainOutcome::Delivered { remaining: 0 }
        } else {
            DrainOutcome::Busy
        };
        assert_eq!(
            drainer.drain_thread_sync(&claimed.thread_id, &store, &inbox, &ctx, tick_now),
            expected
        );
        drop(guard);
    }
    assert_eq!(wave2_order, vec!["thread-a", "thread-b", "thread-c"]);
}

#[test]
fn feed_rejects_leading_and_trailing_control_chars_in_urls() {
    let rss = concat!(
        "<rss version=\"2.0\"><channel><title>x</title>",
        "<item><guid>ctl-1</guid><title>leading newline</title><link>\nhttps://example.com/a\r</link></item>",
        "<item><guid>ctl-2</guid><title>leading tab</title><link>\thttps://example.com/b</link></item>",
        "<item><guid>ctl-3</guid><title>trailing tab</title><link>https://example.com/c\t</link></item>",
        "<item><guid>ok-spaces</guid><title>space trim</title><link> https://example.com/ok </link></item>",
        "</channel></rss>"
    );
    let parsed = feed::parse_feed(rss.as_bytes()).unwrap();
    assert_eq!(parsed.len(), 4);
    assert!(parsed[0].link.is_none(), "leading/trailing LF/CR URL must be rejected");
    assert!(parsed[1].link.is_none(), "leading TAB URL must be rejected");
    assert!(parsed[2].link.is_none(), "trailing TAB URL must be rejected");
    assert_eq!(parsed[3].link.as_deref(), Some("https://example.com/ok"));
    assert!(parsed[3].valid());

    let atom = concat!(
        "<feed xmlns=\"http://www.w3.org/2005/Atom\"><entry>",
        "<id>atom-ctl</id><title>atom</title>",
        "<link rel=\"alternate\" href=\"&#10;https://example.com/atom&#13;\"/>",
        "</entry></feed>"
    );
    let atom_items = feed::parse_feed(atom.as_bytes()).unwrap();
    assert_eq!(atom_items.len(), 1);
    assert!(
        atom_items[0].link.is_none(),
        "Atom href with leading/trailing LF/CR must be rejected"
    );

    let starred =
        br#"[{"full_name":"o/r","description":"d","html_url":"\nhttps://github.com/o/r\r"}]"#;
    let repos = feed::parse_github_starred(starred).unwrap();
    assert_eq!(repos.len(), 1);
    assert!(
        repos[0].link.is_none(),
        "GitHub html_url with leading/trailing control chars must be rejected"
    );
}

#[test]
fn auto_routing_detects_older_ml_account_watch_behind_newer_delegate_completions() {
    let tmp = TempDir::new("fw-xwatch-auto-ml-window");
    let store = Arc::new(Mutex::new(ThreadStore::open(tmp.path()).unwrap()));
    create_thread(&store, "auto-interleaved", "auto", "auto");
    create_thread(&store, "auto-older-delegates", "auto", "auto");
    let inbox = Arc::new(WakeInbox::open(tmp.path()).unwrap());

    // Thread 1: 1 older ML account_watch_item + 16 newer delegate_completions.
    // `try_apply_to_prompt` interleaves lanes by `emitted_at`, so the older ML item lands first.
    let batch1 = crate::storage::nonce().unwrap();
    assert!(inbox.push_account_batch(
        &batch1,
        "auto-interleaved",
        "2026-12-18T02:55:00Z",
        vec![json!({
            "source": "x_watch",
            "account": "dextune",
            "source_kind": "x_post",
            "id": "ml-older-1",
            "title": "DeepSeek Qwen local LLM quantization and vector embeddings",
            "url": "https://x.com/dextune/status/941",
        })],
    ));
    for i in 0..crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT {
        let run_id = format!("del_newer_{i}");
        inbox
            .complete_delegate(
                "auto-interleaved",
                &run_id,
                json!({"run_id": run_id, "parent_thread_id": "auto-interleaved", "state": "completed"}),
                format!("2026-12-18T03:00:{i:02}Z"),
            )
            .unwrap();
    }
    assert!(
        inbox.has_pending_ml_account_watch(
            "auto-interleaved",
            crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT,
        ),
        "older ML account_watch_item ahead of newer delegate completions must set touches_ml"
    );

    // Thread 2: 16 strictly older delegate_completions + 1 newer ML account_watch_item.
    // All 16 notice slots are taken by the older completions, so the newer ML item is outside the window.
    for i in 0..crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT {
        let run_id = format!("del_older_{i}");
        inbox
            .complete_delegate(
                "auto-older-delegates",
                &run_id,
                json!({"run_id": run_id, "parent_thread_id": "auto-older-delegates", "state": "completed"}),
                format!("2026-12-18T02:50:{i:02}Z"),
            )
            .unwrap();
    }
    let batch2 = crate::storage::nonce().unwrap();
    assert!(inbox.push_account_batch(
        &batch2,
        "auto-older-delegates",
        "2026-12-18T03:00:00Z",
        vec![json!({
            "source": "x_watch",
            "account": "dextune",
            "source_kind": "x_post",
            "id": "ml-newer-1",
            "title": "DeepSeek Qwen local LLM quantization and vector embeddings",
            "url": "https://x.com/dextune/status/942",
        })],
    ));
    assert!(
        !inbox.has_pending_ml_account_watch(
            "auto-older-delegates",
            crate::web_host_routes::MAX_QUEUED_WAKE_NOTICES_PER_PROMPT,
        ),
        "ML account_watch_item strictly beyond the 16 older delegate completions is outside this batch"
    );

    // End-to-end auto selection: Claude has lower usage than Codex, so without `has_pending_ml_account_watch`
    // detecting the older ML item, `auto` would mis-select Claude and fail with 409.
    let exec = RecordingExecutor::always_ok();
    let cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_prompt_threads(Arc::clone(&store))
        .with_prompt_wake_inbox(Arc::clone(&inbox));
    let as_of = now().to_rfc3339();
    let reset = (now() + chrono::Duration::hours(3)).to_rfc3339();
    let status = json!({
        "snapshot_at": as_of,
        "provider_pacing_modes": {},
        "meters": {
            "claude": {
                "ok": true,
                "as_of": as_of,
                "five_hour": {"pct": 5.0, "resets_at": reset},
                "weekly": {"pct": 5.0, "resets_at": reset},
            },
            "codex": {
                "ok": true,
                "as_of": as_of,
                "five_hour": {"pct": 40.0, "resets_at": reset},
                "weekly": {"pct": 40.0, "resets_at": reset},
            },
        }
    });
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": true},
        "bonsai": {"enabled": false},
    });
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let body = serde_json::to_vec(&json!({
        "thread_id": "auto-interleaved",
        "provider": "auto",
        "prompt": "Summarize queued thread updates",
        "record_in_thread": true,
    }))
    .unwrap();
    let resp = respond_api_prompt_with_all_stores(
        None,
        &body,
        &snap,
        Some(&cfg),
        None,
        None,
        None,
        None,
        now(),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert_ne!(
        calls[0].provider, "claude",
        "auto routing must select an ML-eligible provider instead of Claude"
    );
    assert!(
        calls[0].prompt.contains("https://x.com/dextune/status/941"),
        "older ML account_watch_item must be delivered in the prompt batch"
    );
}

#[test]
fn reconcile_applied_wakes_fails_closed_when_account_sidecar_is_unavailable_on_initial_refresh() {
    let tmp = TempDir::new("fw-xwatch-reconcile-initial-sidecar-unavail");
    let inbox = WakeInbox::open(tmp.path()).unwrap();
    push_items(
        &inbox,
        DEFAULT_TARGET_THREAD,
        vec![(
            "dextune",
            "id-unavail-1".into(),
            "Recorded on assistant reply before crash",
            "https://x.com/dextune/status/951".into(),
        )],
    );
    let recorded: std::collections::HashSet<u64> = [1_u64].into_iter().collect();
    let account_path = tmp.path().join("account-wake-events.json");
    let backup = fs::read(&account_path).unwrap();
    fs::write(&account_path, b"{corrupt-account-sidecar").unwrap();

    assert_eq!(
        inbox.reconcile_applied_wakes(DEFAULT_TARGET_THREAD, &recorded),
        Err((503, "wake_refresh_failed")),
        "unavailable account sidecar on initial refresh must fail closed instead of returning Ok(())"
    );

    fs::write(&account_path, &backup).unwrap();
    assert_eq!(
        inbox.reconcile_applied_wakes(DEFAULT_TARGET_THREAD, &recorded),
        Ok(())
    );
    assert!(
        inbox
            .pending_account_watch_for_thread_fresh(DEFAULT_TARGET_THREAD)
            .unwrap()
            .is_empty(),
        "once recovered, recorded seq 1 must be durably acknowledged"
    );
}

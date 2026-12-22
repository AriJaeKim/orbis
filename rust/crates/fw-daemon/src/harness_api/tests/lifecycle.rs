use super::*;
use crate::{
    context_policy::{AutoClearTrigger, ContextPolicy},
    model_registry::{Capabilities, MIN_SAMPLES, Observation},
    threads::{MAIN_CONSOLE_THREAD_ID as ID, NewMessage, ThreadKey, ThreadStore},
};
use chrono::Utc;

fn append(store: &ThreadStore, role: &str, text: &str) {
    store
        .append_message(
            ID,
            NewMessage {
                id: None,
                role: role.into(),
                content: text.into(),
                finish_reason: None,
                partial: false,
            },
            chrono::Utc::now(),
        )
        .unwrap();
}

fn body(used: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":"continue",
        "thread_id":ID, "used_tokens":used,
    }))
    .unwrap()
}

fn policy() -> ContextPolicy {
    ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: true,
        auto_clear_threshold_tokens: Some(9500),
        ..Default::default()
    }
}

fn action(response: Response) -> Value {
    assert_eq!(
        response.status,
        200,
        "{:?}",
        String::from_utf8_lossy(&response.body)
    );
    serde_json::from_slice::<Value>(&response.body).unwrap()["context_action"].clone()
}

#[test]
fn auto_clear_disabled_by_thread_override_allows_prompt_at_global_threshold() {
    let dir = crate::storage::tests::TempDir::new("clear-override");
    let store = ThreadStore::open(dir.path()).unwrap();
    store.set_context_policy(policy()).unwrap();
    append(&store, "assistant", "latest work");
    let key = crate::threads::ThreadKey::parse(ID).unwrap();
    let patch = serde_json::from_value(json!({"overrides":{"auto_clear_enabled":false}})).unwrap();
    store
        .patch_thread_profile(&key, patch, chrono::Utc::now())
        .unwrap();
    let upstream = spawn_upstream(completion("pong", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store.clone());
    let result = action(post_with_sessions(&service, Some(&sessions), &body(9500)));
    assert_ne!(result, "clear_with_handoff");
    assert!(store.get_thread(ID).unwrap().clear_events.is_empty());
    assert!(store.load_bookmark(&key).unwrap().is_none());
}

#[test]
fn hold_compact_verified_clear_then_restore_after_reopen() {
    let dir = temp_sessions_dir("lifecycle");
    let store = ThreadStore::open(&dir).unwrap();
    store.set_context_policy(policy()).unwrap();
    store
        .registry
        .ingest_discovered_models(
            "bonsai",
            [(
                DEFAULT_BONSAI_MODEL,
                Capabilities {
                    context_window_tokens: Some(10_000),
                    ..Default::default()
                },
            )],
            chrono::Utc::now(),
        )
        .unwrap();
    for _ in 0..MIN_SAMPLES {
        store
            .registry
            .record_live_observation(
                DEFAULT_BONSAI_MODEL,
                Observation {
                    ttft_ms: Some(200),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let original = format!("early goal {}", "maintain state ".repeat(500));
    append(&store, "user", &original);
    for (role, text) in [
        ("assistant", "first answer"),
        ("user", "second question"),
        ("assistant", "second answer"),
        ("user", "third question"),
        (
            "assistant",
            "ready for review\npassword: hidden-fixture-value",
        ),
    ] {
        append(&store, role, text);
    }
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store.clone());
    let post = |n| post_with_sessions(&service, Some(&sessions), &body(n));
    let set_clear = |enabled: bool| {
        let patch =
            serde_json::from_value(json!({"overrides":{"auto_clear_enabled":enabled}})).unwrap();
        let key = crate::threads::ThreadKey::parse(ID).unwrap();
        store
            .patch_thread_profile(&key, patch, chrono::Utc::now())
            .unwrap();
    };
    // The saved 9.5K clear limit would land after the 8.5K compact backstop, so it moves to 60%.
    assert_eq!(action(post(5999)), "hold");
    assert!(
        upstream_messages(&upstream, 0)
            .iter()
            .any(|m| m["content"] == original)
    );
    // Only a thread that cannot clear reaches the compact backstop.
    set_clear(false);
    assert_eq!(action(post(8500)), "compact");
    let compact = upstream_messages(&upstream, 1);
    assert!(!compact.iter().any(|m| m["content"] == original));
    assert!(
        compact
            .iter()
            .any(|m| m["content"].as_str().unwrap().contains("early goal"))
    );
    assert!(sessions.get_thread(ID).unwrap().clear_events.is_empty());
    set_clear(true);
    assert_eq!(action(post(6000)), "clear_with_handoff");
    let thread = sessions.get_thread(ID).unwrap();
    assert_eq!(thread.clear_events.len(), 1);
    assert_eq!(thread.messages[0].content, original);
    let query = serde_json::from_value(json!({"query":"historical goal"})).unwrap();
    let search =
        crate::thread_rag::search_records(std::slice::from_ref(&thread), &[], &query).unwrap();
    assert_eq!(search.indexed_messages, 1);
    assert!(search.hits.is_empty());
    let saved = thread.messages.last().unwrap();
    assert_eq!(saved.id, thread.clear_events[0].handoff_message_id);
    assert!(saved.content.contains("ready for review"));
    assert!(!saved.content.contains("hidden-fixture-value"));
    let cleared = upstream_messages(&upstream, 2);
    assert!(cleared.iter().any(|m| m["content"] == saved.content));
    assert!(!format!("{cleared:?}").contains("early goal"));
    let reopened = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
    assert_eq!(
        action(post_with_sessions(&service, Some(&reopened), &body(50))),
        "hold"
    );
    assert_eq!(upstream_messages(&upstream, 3), cleared);

    let path = dir
        .join("sessions/threads")
        .join(format!("{ID}.messages.jsonl"));
    let log = std::fs::read_to_string(&path).unwrap();
    for broken in [
        log.replace("ready for review", "tampered"),
        log.replace(&saved.id, "wrong_id"),
    ] {
        std::fs::write(&path, broken).unwrap();
        assert_eq!(post(50).status, 409);
        let corrupt = sessions.get_thread(ID).unwrap();
        assert!(
            crate::portable_handoff::Export::default()
                .build(&corrupt, &policy())
                .is_err()
        );
        assert_eq!(
            crate::thread_rag::search_records(&[corrupt], &[], &query)
                .unwrap()
                .indexed_messages,
            0
        );
    }
    let missing = log
        .lines()
        .filter(|line| !line.contains(&saved.id))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{missing}\n")).unwrap();
    assert_eq!(post(50).status, 500);
    assert_eq!(upstream.requests.lock().unwrap().len(), 4);
}

#[test]
fn suppressed_compaction_preserves_outbound_prefix_and_new_turns_after_restart() {
    let dir = temp_sessions_dir("compact-replay");
    let store = ThreadStore::open(&dir).unwrap();
    let mut p = policy();
    p.auto_clear_enabled = false;
    p.auto_clear_threshold_tokens = None;
    p.auto_compact_threshold_tokens = Some(4000);
    store.set_context_policy(p).unwrap();
    let original = format!("goal {}", "keep working ".repeat(500));
    append(&store, "user", &original);
    for _ in 0..6 {
        append(&store, "assistant", "recent");
    }
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let post = |sessions: &SessionService, used| {
        action(post_with_sessions(&service, Some(sessions), &body(used)))
    };
    let sessions = SessionService::without_runner(store.clone());
    assert_eq!(post(&sessions, 8500), "compact");
    let first = upstream_messages(&upstream, 0);
    assert!(
        first
            .iter()
            .any(|m| m["content"].as_str().unwrap().contains("goal")),
        "{first:?}"
    );
    assert!(!first.iter().any(|m| m["content"] == original));
    assert_eq!(post(&sessions, 8500), "hold");
    assert_eq!(upstream_messages(&upstream, 1), first);
    drop(sessions);
    append(&store, "assistant", "new answer");
    drop(store);
    let reopened = SessionService::without_runner(ThreadStore::open(&dir).unwrap());
    assert_eq!(post(&reopened, 8500), "hold");
    let after = upstream_messages(&upstream, 2);
    assert_eq!(after[..first.len() - 1], first[..first.len() - 1]);
    assert_eq!(after[first.len() - 1]["content"], "new answer");
    assert_eq!(after.last().unwrap()["content"], "continue");
    assert_eq!(post(&reopened, 100), "hold");
    assert!(
        upstream_messages(&upstream, 3)
            .iter()
            .any(|m| m["content"] == original)
    );
}

#[test]
fn missing_handoff_and_stale_tail_never_dispatch_or_clear() {
    let dir = temp_sessions_dir("missing");
    let store = ThreadStore::open(&dir).unwrap();
    store.set_context_policy(policy()).unwrap();
    append(&store, "user", "no assistant state yet");
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store.clone());
    let prompt = body(9500);
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), &prompt).status,
        409
    );
    append(&store, "assistant", "handoff to preserve");
    let prepared = service
        .prepare_with_sessions(&prompt, Some(&sessions))
        .ok()
        .unwrap();
    append(&store, "user", "concurrent append");
    assert_eq!(service.execute(prepared).status, 409);
    let after = store.get_thread(ID).unwrap();
    assert!(after.clear_events.is_empty());
    assert_eq!(after.messages.last().unwrap().content, "concurrent append");
    assert!(upstream.requests.lock().unwrap().is_empty());
}

#[test]
fn oversized_pin_blocks_dispatch_with_policy_off_and_before_unsafe_clear() {
    let dir = temp_sessions_dir("oversized-pin");
    let store = ThreadStore::open(&dir).unwrap();
    let (_, thread) = store
        .append_project_output(
            "demo",
            "note",
            &"long note ".repeat(500),
            Some(json!({"pinned":true})),
        )
        .unwrap();
    store
        .append_project_output("demo", "status", "recent work", None)
        .unwrap();
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store.clone());
    let prompt = json!({
        "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":"continue",
        "thread_id":thread.id, "used_tokens":9500, "max_context_bytes":2048,
    })
    .to_string();
    let post = || post_with_sessions(&service, Some(&sessions), prompt.as_bytes());
    let assert_blocked = || {
        let blocked = post();
        assert_eq!(blocked.status, 400);
        assert!(String::from_utf8_lossy(&blocked.body).contains("protected_context_too_large"));
        assert!(upstream.requests.lock().unwrap().is_empty());
    };
    assert_blocked();
    store.set_context_policy(policy()).unwrap();
    assert_blocked();
    assert!(
        store
            .get_thread(&thread.id)
            .unwrap()
            .clear_events
            .is_empty()
    );
}

#[test]
fn registry_recommendation_respects_provider_and_manual_policy() {
    let dir = temp_sessions_dir("registry");
    let store = ThreadStore::open(&dir).unwrap();
    store
        .registry
        .ingest_discovered_models(
            "bonsai",
            [(
                DEFAULT_BONSAI_MODEL,
                Capabilities {
                    context_window_tokens: Some(10_000),
                    ..Default::default()
                },
            )],
            chrono::Utc::now(),
        )
        .unwrap();
    for _ in 0..MIN_SAMPLES {
        store
            .registry
            .record_live_observation(
                DEFAULT_BONSAI_MODEL,
                Observation {
                    ttft_ms: Some(100),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let mut input: PromptBody = serde_json::from_slice(&body(8500)).unwrap();
    let resolve = |p: &ContextPolicy, i: &PromptBody| {
        context::resolve_policy(p, i, &store.registry).unwrap()
            .0
            .auto_compact_threshold_tokens
    };
    let mut p = ContextPolicy::default();
    assert_eq!(resolve(&p, &input), Some(8500));
    input.target = "other".into();
    assert_eq!(resolve(&p, &input), None);
    input.target = "bonsai".into();
    p.auto_compact_threshold_tokens = Some(6000);
    assert_eq!(resolve(&p, &input), Some(6000));
    p.auto_compact_threshold_tokens = None;
    p.auto_compact_threshold_pct = 70;
    assert_eq!(resolve(&p, &input), None);
    p.auto_compact_threshold_pct = 85;
    p.auto_clear_threshold_tokens = Some(8000);
    assert_eq!(resolve(&p, &input), None);
}

fn assemble(
    store: &ThreadStore,
    x: &PromptBody,
) -> Result<super::super::context::Assembly, Response> {
    let thread = store.get_thread("main-console").unwrap();
    assemble_thread_messages(
        &thread,
        None,
        "continue".into(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        x,
        &store.context_policy().unwrap(),
        store,
        Utc::now(),
    )
}

fn observation() -> PromptBody {
    PromptBody {
        target: "codex".into(),
        model: "gpt-6.3-astra".into(),
        model_max_tokens: Some(200_000),
        used_tokens: Some(200_001),
        ..Default::default()
    }
}

#[test]
fn prompt_load_accepts_legacy_thresholds_and_clears_over_window() {
    let dir = crate::storage::tests::TempDir::new("legacy-effective");
    let store = ThreadStore::open(dir.path()).unwrap();
    append(&store, "assistant", "completed work");
    let key = ThreadKey::parse("main-console").unwrap();
    for pct in [55, 95] {
        let patch = serde_json::from_value(json!({"overrides":{"auto_compact_threshold_pct":pct}}))
            .unwrap();
        store.patch_thread_profile(&key, patch, Utc::now()).unwrap();
        let prepared = assemble(&store, &observation()).unwrap();
        assert!(prepared.clear.is_some());
    }
}

#[test]
fn prompt_opt_outs_do_not_block_at_ceiling() {
    let dir = crate::storage::tests::TempDir::new("optouts");
    let store = ThreadStore::open(dir.path()).unwrap();
    append(&store, "assistant", "completed work");
    let key = ThreadKey::parse("main-console").unwrap();
    for (target, model) in [("claude", "claude-opus-5-5"), ("codex", "gpt-6.3-astra")] {
        for armed in [true, false] {
            store
                .update_thread_runtime(&key, Utc::now(), |r| r.hysteresis_armed = armed)
                .unwrap();
            for policy in [
                ContextPolicy {
                    auto_clear_enabled: false,
                    ..Default::default()
                },
                ContextPolicy {
                    auto_clear_enabled: false,
                    auto_compact_enabled: false,
                    ..Default::default()
                },
                ContextPolicy {
                    auto_bookmark_enabled: false,
                    ..Default::default()
                },
                ContextPolicy {
                    auto_restore_enabled: false,
                    ..Default::default()
                },
                ContextPolicy {
                    auto_clear_trigger: AutoClearTrigger::ManualOnly,
                    ..Default::default()
                },
            ] {
                store.set_context_policy(policy).unwrap();
                for used in [190_000, 200_001] {
                    let x = PromptBody {
                        target: target.into(),
                        model: model.into(),
                        used_tokens: Some(used),
                        ..observation()
                    };
                    assert!(assemble(&store, &x).unwrap().clear.is_none());
                }
            }
        }
    }
}

#[test]
fn prompt_defers_clear_for_live_delegate_or_unverifiable_checkout() {
    let dir = crate::storage::tests::TempDir::new("prompt-blocker");
    let store = ThreadStore::open(dir.path()).unwrap();
    append(&store, "assistant", "work in progress");
    let key = ThreadKey::parse("main-console").unwrap();
    store
        .update_thread_runtime(&key, Utc::now(), |r| r.hysteresis_armed = false)
        .unwrap();
    for bindings in [
        json!({"worktree_path":dir.path().join("missing")}),
        Value::Null,
    ] {
        if bindings.is_null() {
            store
                .create_delegate(
                    crate::threads::NewDelegate {
                        id: None,
                        parent_thread_id: "main-console".into(),
                        provider: "codex".into(),
                        model: "gpt-6.3-astra".into(),
                        worktree: None,
                    },
                    Utc::now(),
                )
                .unwrap();
        }
        store
            .patch_thread_profile(
                &key,
                serde_json::from_value(json!({"bindings":bindings})).unwrap(),
                Utc::now(),
            )
            .unwrap();
        let err = assemble(&store, &observation()).err().unwrap();
        assert_eq!(err.status, 409);
        assert!(String::from_utf8_lossy(&err.body).contains("context_ceiling_blocked"));
    }
    assert!(
        store
            .get_thread("main-console")
            .unwrap()
            .clear_events
            .is_empty()
    );
}

#[test]
fn alias_and_large_usage_fall_back_in_harness_prompt() {
    let dir = crate::storage::tests::TempDir::new("alias-harness");
    let store = ThreadStore::open(dir.path()).unwrap();
    append(&store, "assistant", "completed work");
    let upstream = spawn_upstream(completion("pong", json!({})));
    let mut cfg = config_for(&upstream.base_url, IO_TIMEOUT);
    let local = cfg.targets.remove("lmstudio").unwrap();
    cfg.targets.insert("custom".into(), local.clone());
    cfg.targets.insert("codex".into(), local);
    let svc = Arc::new(HarnessService::from_config(cfg));
    let sessions = SessionService::without_runner(store);
    for (target, used) in [("custom", 500), ("codex", 2_000_001)] {
        let body = json!({"target":target,"model":"gpt-6.3-astra","prompt":"next","thread_id":"main-console",
            "used_tokens":used,"model_max_tokens":200000}).to_string();
        let r = post_with_sessions(&svc, Some(&sessions), body.as_bytes());
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    }
}

#[test]
fn second_clear_replaces_previous_snapshot_in_restore_budget() {
    let dir = crate::storage::tests::TempDir::new("second-clear");
    let store = ThreadStore::open(dir.path()).unwrap();
    store
        .set_context_policy(ContextPolicy {
            auto_clear_threshold_tokens: Some(4000),
            ..Default::default()
        })
        .unwrap();
    for generation in 1..=2 {
        append(
            &store,
            "assistant",
            &format!("stage {generation} {}", "notes ".repeat(400)),
        );
        let x = PromptBody {
            target: "local".into(),
            ..observation()
        };
        let plan = assemble(&store, &x).unwrap().clear.unwrap();
        let cost = crate::handoff_budget::estimate_text_tokens(&plan.summary);
        let x = PromptBody {
            frozen_tokens: 3999 - cost,
            ..x
        };
        let plan = assemble(&store, &x).unwrap().clear.unwrap();
        store.commit_auto_clear(plan).unwrap();
        assert_eq!(
            store.get_thread("main-console").unwrap().clear_events.len(),
            generation
        );
    }
}

#[test]
fn prompt_idle_clear_uses_caller_clock_and_effort_window() {
    let dir = crate::storage::tests::TempDir::new("idle-clock");
    let store = ThreadStore::open(dir.path()).unwrap();
    append(&store, "assistant", "done");
    let thread = store.get_thread(ID).unwrap();
    let then = chrono::DateTime::parse_from_rfc3339(&thread.updated_at)
        .unwrap()
        .to_utc();
    let policy = ContextPolicy {
        auto_clear_trigger: AutoClearTrigger::AfterIdleMinutes(5),
        auto_select_window: Some(true),
        ..Default::default()
    };
    let x = PromptBody {
        task: Some(crate::context_policy::ContextTaskKind::Standard),
        effort: Some(crate::context_policy::ContextEffort::High),
        used_tokens: Some(1000),
        ..observation()
    };
    for minutes in [4, 5] {
        let now = then + chrono::Duration::minutes(minutes);
        let result = assemble_thread_messages(
            &thread,
            None,
            "next".into(),
            DEFAULT_THREAD_CONTEXT_BYTES,
            &x,
            &policy,
            &store,
            now,
        )
        .unwrap();
        assert_eq!(
            result.clear.map(|plan| plan.at),
            (minutes == 5).then_some(now)
        );
    }
}

#[test]
fn replay_five_entry_summary_before_deduplicating_matching_prompt_after_restart() {
    let dir = crate::storage::tests::TempDir::new("five-turn-replay");
    let store = ThreadStore::open(dir.path()).unwrap();
    let mut p = policy();
    p.auto_clear_enabled = false;
    p.auto_clear_threshold_tokens = None;
    p.auto_compact_threshold_tokens = Some(4000);
    store.set_context_policy(p).unwrap();
    let original = format!("goal {}", "keep working ".repeat(500));
    append(&store, "user", &original);
    for _ in 0..3 {
        append(&store, "assistant", "recent");
    }
    append(&store, "user", "repeat this");
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store);
    assert_eq!(action(post_with_sessions(&service, Some(&sessions), &body(8500))), "compact");
    let first = upstream_messages(&upstream, 0);
    assert!(!first.iter().any(|m| m["content"] == original));
    drop(sessions);

    let reopened = SessionService::without_runner(ThreadStore::open(dir.path()).unwrap());
    let mut retry: Value = serde_json::from_slice(&body(8500)).unwrap();
    retry["prompt"] = json!("repeat this");
    let response = post_with_sessions(&service, Some(&reopened), &serde_json::to_vec(&retry).unwrap());
    assert_eq!(action(response), "hold");
    let after = upstream_messages(&upstream, 1);
    assert_eq!(after, first[..first.len() - 1]);
    assert_eq!(after.last().unwrap()["content"], "repeat this");
}

#[test]
fn native_restore_trims_nonempty_history_and_clamps_inflated_window() {
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    let dir = crate::storage::tests::TempDir::new("native-restore-window");
    let store = ThreadStore::open(dir.path()).unwrap();
    store.set_context_policy(ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: true,
        ..Default::default()
    }).unwrap();
    store.registry.ingest_discovered_models("bonsai", [(DEFAULT_BONSAI_MODEL, Capabilities {
        context_window_tokens: Some(4096), ..Default::default()
    })], Utc::now()).unwrap();
    append(&store, "assistant", &"x".repeat(3000));
    append(&store, "user", "latest question");
    let key = ThreadKey::parse(ID).unwrap();
    let save = |summary: &str| {
        let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":summary})).unwrap();
        store.save_bookmark(&key, input.into(), Utc::now()).unwrap();
    };
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(&upstream.base_url, IO_TIMEOUT)));
    let sessions = SessionService::without_runner(store.clone());
    let request = json!({"target":"bonsai","model":DEFAULT_BONSAI_MODEL,"thread_id":ID,
        "prompt":"continue","model_max_tokens":200000}).to_string();
    let post = || post_with_sessions(&service, Some(&sessions), request.as_bytes());
    save(&"b".repeat(2400));
    assert_eq!(post().status, 413);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
    save("saved progress");
    let revision = store.thread_profile(&key).unwrap().revision;
    for status in [413, 503] {
        let refused = spawn_upstream(Upstream::Reply { status, body: "{}".into() });
        let rejecting = Arc::new(HarnessService::from_config(config_for(&refused.base_url, IO_TIMEOUT)));
        let response = post_with_sessions(&rejecting, Some(&sessions), request.as_bytes());
        assert_eq!(response.status, if status == 413 { 413 } else { 502 });
        assert!(upstream_messages(&refused, 0).iter().any(|m| m["content"].as_str().unwrap().contains("saved progress")));
        let profile = store.thread_profile(&key).unwrap();
        assert_eq!(profile.revision, revision);
        assert!(profile.runtime.restored_bookmark_sha.is_none() && profile.runtime.last_restore_sha.is_none());
    }
    action(post());
    let messages = upstream_messages(&upstream, 0);
    assert!(messages.iter().any(|m| m["content"] == "latest question"));
    assert!(messages.iter().any(|m| m["content"].as_str().unwrap().contains("saved progress")));
    assert!(!messages.iter().any(|m| m["content"].as_str().unwrap().contains("xxxx")));
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_some());
}

#[test]
fn matching_clear_snapshot_checks_assistant_excerpt_without_a_binding() {
    let dir = crate::storage::tests::TempDir::new("snapshot-excerpt");
    let store = ThreadStore::open(dir.path()).unwrap();
    let work = "Continue training embeddings";
    append(&store, "assistant", work);
    let plan = store.get_thread(ID).unwrap().plan_clear(work, Utc::now()).unwrap();
    store.commit_auto_clear(plan).unwrap();
    let key = ThreadKey::parse(ID).unwrap();
    assert_ne!(store.thread_profile(&key).unwrap().bindings.ml_claude_excluded, Some(true));
    for (target, model) in [("bonsai", DEFAULT_BONSAI_MODEL), ("claude", "claude-opus-5-5")] {
        let input = PromptBody {
            target: target.into(), model: model.into(), used_tokens: Some(100), ..observation()
        };
        let err = assemble(&store, &input).err().unwrap();
        assert_eq!(err.status, 409);
        assert!(String::from_utf8_lossy(&err.body).contains("ml_provider_excluded"));
    }
    let input = PromptBody { used_tokens: Some(100), ..observation() };
    let turn = assemble(&store, &input).unwrap();
    assert_eq!(turn.messages[0].content.matches(work).count(), 1);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
}

#[test]
fn deferred_clear_cannot_be_replaced_at_the_next_threshold() {
    let dir = crate::storage::tests::TempDir::new("deferred-clear");
    let store = ThreadStore::open(dir.path()).unwrap();
    store.set_context_policy(policy()).unwrap();
    append(&store, "assistant", "original handoff");
    let input = PromptBody { used_tokens: Some(9500), ..observation() };
    let mut plan = assemble(&store, &input).unwrap().clear.unwrap();
    plan.defer_restore = true;
    let first = store.commit_auto_clear(plan).unwrap();
    append(&store, "assistant", "later work");
    let next = assemble(&store, &input).unwrap();
    assert!(next.clear.is_none());
    assert!(next.messages[0].content.contains("original handoff"));
    let key = ThreadKey::parse(ID).unwrap();
    let (profile, saved) = store.load_bookmark_with_profile(&key).unwrap();
    assert_eq!(saved.unwrap().bookmark.content_sha256, first.content_sha256);
    assert!(profile.runtime.restored_bookmark_sha.is_none());
    assert!(profile.runtime.last_restore_sha.is_none());
    assert_eq!(store.get_thread(ID).unwrap().clear_events.len(), 1);
    next.projection.unwrap().commit(&store).unwrap();
    assert_eq!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha, Some(first.content_sha256));
}

#[test]
fn native_fresh_clear_checks_small_window_and_pre_clear_pin_isolation() {
    for (pin, status, code) in [
        ("p".repeat(2400), 503, "registry_unavailable"),
        ("p".repeat(2400), 413, "protected_context_too_large"),
        ("Continue training embeddings".into(), 409, "ml_provider_excluded"),
    ] {
        let dir = crate::storage::tests::TempDir::new("native-clear-pin");
        let store = ThreadStore::open(dir.path()).unwrap();
        store.set_context_policy(ContextPolicy { auto_clear_threshold_tokens: Some(4000), ..policy() }).unwrap();
        store.registry.ingest_discovered_models("bonsai", [(DEFAULT_BONSAI_MODEL, Capabilities {
            context_window_tokens: Some(4096), ..Default::default()
        })], Utc::now()).unwrap();
        store.append_project_output("demo", "note", &pin, Some(json!({"pinned":true}))).unwrap();
        let (_, mut thread) = store.append_project_output("demo", "status", "ready", None).unwrap();
        let key = ThreadKey::parse(&thread.id).unwrap();
        if status == 503 {
            std::fs::write(dir.path().join("model_registry.json"), "{").unwrap();
        }
        if status == 409 {
            store.commit_auto_clear(thread.plan_clear("ready", Utc::now()).unwrap()).unwrap();
            thread = store.get_thread(&thread.id).unwrap();
            assert_ne!(store.thread_profile(&key).unwrap().bindings.ml_claude_excluded, Some(true));
        }
        let upstream = spawn_upstream(completion("unexpected", json!({})));
        let service = Arc::new(HarnessService::from_config(config_for(&upstream.base_url, IO_TIMEOUT)));
        let sessions = SessionService::without_runner(store.clone());
        let body = json!({"target":"bonsai","model":DEFAULT_BONSAI_MODEL,"thread_id":thread.id,
            "prompt":"next","used_tokens":if status != 409 {4100} else {100}});
        let response = post_with_sessions(&service, Some(&sessions), body.to_string().as_bytes());
        assert_eq!(response.status, status, "{}", String::from_utf8_lossy(&response.body));
        assert!(String::from_utf8_lossy(&response.body).contains(code));
        assert_eq!(store.get_thread(&thread.id).unwrap(), thread);
        let (profile, saved) = store.load_bookmark_with_profile(&key).unwrap();
        assert_eq!(saved.is_none(), status != 409);
        assert!(profile.runtime.restored_bookmark_sha.is_none());
        assert!(upstream.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn concurrent_native_restores_reserve_per_thread_and_release_on_failure() {
    use crate::native_harness::{ChatTransport, ChatTransportRequest, ChatTransportResponse};
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    use std::sync::mpsc;

    struct GatedTransport {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<Result<ChatTransportResponse, NativeHarnessError>>>,
        bodies: Mutex<Vec<String>>,
    }
    impl ChatTransport for GatedTransport {
        fn post_chat_completions(
            &self,
            req: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            self.bodies
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&req.body_json).into_owned());
            let _ = self.entered.send(());
            self.release.lock().unwrap().recv().unwrap()
        }
    }

    let dir = crate::storage::tests::TempDir::new("native-concurrent-restore");
    let store = ThreadStore::open(dir.path()).unwrap();
    store
        .set_context_policy(ContextPolicy {
            auto_clear_enabled: false,
            auto_compact_enabled: false,
            auto_restore_enabled: true,
            ..Default::default()
        })
        .unwrap();
    let key = ThreadKey::parse(ID).unwrap();
    let save: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"saved progress"})).unwrap();
    store.save_bookmark(&key, save.into(), Utc::now()).unwrap();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let transport = Arc::new(GatedTransport {
        entered: entered_tx,
        release: Mutex::new(release_rx),
        bodies: Mutex::new(Vec::new()),
    });
    let mut cfg = config_for("http://127.0.0.1:8089", IO_TIMEOUT);
    cfg.max_concurrent = 2;
    let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(EnvSecretProvider));
    let service = Arc::new(HarnessService::new(cfg, runner));
    let sessions = Arc::new(SessionService::without_runner(store.clone()));
    let req = json!({
        "target":"bonsai","model":DEFAULT_BONSAI_MODEL,"thread_id":ID,"prompt":"continue"
    })
    .to_string();

    // Phase 1: concurrent request is rejected while request 1 is in flight; failure releases reservation.
    let (s1, sess1, b1) = (Arc::clone(&service), Arc::clone(&sessions), req.clone());
    let first = thread::spawn(move || post_with_sessions(&s1, Some(&sess1), b1.as_bytes()));
    entered_rx.recv().unwrap();
    let blocked = post_with_sessions(&service, Some(&sessions), req.as_bytes());
    assert_eq!(blocked.status, 409, "{}", String::from_utf8_lossy(&blocked.body));
    assert!(String::from_utf8_lossy(&blocked.body).contains("restore_already_in_flight"));
    assert_eq!(transport.bodies.lock().unwrap().len(), 1);
    release_tx.send(Err(NativeHarnessError::TransportIo("offline".into()))).unwrap();
    assert_eq!(first.join().unwrap().status, 502);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());

    // Phase 2: after failure release, retry claims the reservation; pre-prepared duplicate fails after confirm.
    let stale = service.prepare_with_sessions(req.as_bytes(), Some(&sessions)).unwrap();
    let (s2, sess2, b2) = (Arc::clone(&service), Arc::clone(&sessions), req.clone());
    let retry = thread::spawn(move || post_with_sessions(&s2, Some(&sess2), b2.as_bytes()));
    entered_rx.recv().unwrap();
    let blocked2 = post_with_sessions(&service, Some(&sessions), req.as_bytes());
    assert_eq!(blocked2.status, 409);
    assert!(String::from_utf8_lossy(&blocked2.body).contains("restore_already_in_flight"));
    let ok_body = json!({
        "id":"cmpl-1","object":"chat.completion","model":DEFAULT_BONSAI_MODEL,
        "choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
        "usage":{}
    })
    .to_string()
    .into_bytes();
    release_tx.send(Ok(ChatTransportResponse { status: 200, body: ok_body })).unwrap();
    assert_eq!(retry.join().unwrap().status, 200);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_some());
    assert_eq!(service.execute(stale).status, 409);
    assert_eq!(transport.bodies.lock().unwrap().len(), 2);
}

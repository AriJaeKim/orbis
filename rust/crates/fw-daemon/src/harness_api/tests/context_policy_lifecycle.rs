use super::*;
use crate::{
    context_policy::ContextPolicy,
    model_registry::{Capabilities, MIN_SAMPLES, Observation},
    runner::SessionService,
    threads::{
        MAIN_CONSOLE_THREAD_ID as ID, NewMessage, ThreadKey, ThreadStore,
        bookmark::{BookmarkInput, BookmarkSource},
    },
};
use chrono::Utc;
use fw_core::context_precedence::{ContextPrecedencePaths, PrecedenceState, evaluate_from_paths};
use serde_json::{Value, json};
use std::fs;

fn seed_claude_model(store: &ThreadStore, model: &str, window: u64) {
    store
        .registry
        .ingest_discovered_models(
            "claude",
            [(
                model,
                Capabilities {
                    context_window_tokens: Some(window),
                    ..Default::default()
                },
            )],
            Utc::now(),
        )
        .unwrap();
    for _ in 0..MIN_SAMPLES {
        store
            .registry
            .record_live_observation(
                model,
                Observation {
                    ttft_ms: Some(120),
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

fn append_msg(store: &ThreadStore, role: &str, text: &str) {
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
            Utc::now(),
        )
        .unwrap();
}

#[test]
fn saved_and_migrated_policies_never_reject_prompts_with_400_on_200k_model() {
    let cases: [(&str, Value, bool); 4] = [
        (
            "legacy_80_95",
            json!({
                "schema_version": 1,
                "context_policy": {
                    "schema_version": 2,
                    "auto_compact_enabled": true,
                    "auto_compact_threshold_pct": 80,
                    "auto_clear_enabled": true,
                    "auto_clear_trigger": "after_task_handoff",
                    "auto_bookmark_enabled": true,
                    "auto_restore_enabled": true,
                    "auto_clear_threshold_pct": 95,
                    "compact_rearm_pct": 60,
                    "context_window_k_tokens": null
                }
            }),
            false,
        ),
        (
            "legacy_clear_only_190k",
            json!({
                "schema_version": 1,
                "context_policy": {
                    "schema_version": 2,
                    "auto_compact_enabled": true,
                    "auto_compact_threshold_pct": 85,
                    "auto_clear_enabled": true,
                    "auto_clear_trigger": "after_task_handoff",
                    "auto_bookmark_enabled": true,
                    "auto_restore_enabled": true,
                    "auto_clear_threshold_tokens": 190000,
                    "auto_clear_threshold_pct": 60,
                    "context_window_k_tokens": null
                }
            }),
            false,
        ),
        (
            "put_80_85_pct",
            json!({
                "schema_version": 3,
                "auto_compact_enabled": true,
                "auto_compact_threshold_pct": 85,
                "auto_clear_enabled": true,
                "auto_clear_trigger": "after_task_handoff",
                "auto_bookmark_enabled": true,
                "auto_restore_enabled": true,
                "auto_clear_threshold_pct": 80,
                "compact_rearm_pct": 60,
                "context_window_k_tokens": null
            }),
            true,
        ),
        (
            "global_200k_300k_on_200k_model",
            json!({
                "schema_version": 3,
                "auto_compact_enabled": true,
                "auto_compact_threshold_pct": 85,
                "auto_clear_enabled": true,
                "auto_clear_trigger": "after_task_handoff",
                "auto_bookmark_enabled": true,
                "auto_restore_enabled": true,
                "auto_clear_threshold_pct": 60,
                "auto_clear_threshold_tokens": 200000,
                "auto_compact_threshold_tokens": 300000,
                "compact_rearm_pct": 60,
                "context_window_k_tokens": null
            }),
            true,
        ),
    ];

    for (label, raw, use_put) in cases {
        let dir = temp_sessions_dir(&format!("ctx-policy-case-{label}"));
        let state = dir.join("daemon");
        let empty_home = dir.join("empty-home");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&empty_home).unwrap();
        let store = ThreadStore::open(&state).unwrap();
        seed_claude_model(&store, "claude-opus-5-6", 200_000);
        if use_put {
            let policy: ContextPolicy = serde_json::from_value(raw).unwrap();
            store
                .set_context_policy_checked(policy, Some(&empty_home), true)
                .unwrap();
        } else {
            fs::write(
                state.join("sessions/context-policy.json"),
                serde_json::to_vec(&raw).unwrap(),
            )
            .unwrap();
        }
        // Step 1: load from disk
        let loaded = store.context_policy().unwrap();
        // Step 2: verify through verifier on 200K claude-opus-5-6
        let obs = fw_contract::thread_lifecycle::ThreadLifecycleObservation::new(
            "claude".into(),
            "claude-opus-5-6".into(),
            200_000,
            100_000,
        );
        let eval = crate::context_policy::verifier::evaluate(
            &obs,
            &loaded,
            &crate::threads::profile::ThreadRuntime::default(),
        )
        .unwrap_or_else(|e| panic!("verifier failed for {label}: {e}"));
        assert!(
            eval.hard_clear_tokens + crate::context_policy::MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                <= eval.ideal_trigger_tokens,
            "{label}: {eval:?}"
        );
        assert!(eval.ideal_trigger_tokens < 200_000, "{label}: {eval:?}");

        // Step 3: run full prompt through HarnessService (must return HTTP 200, never 400).
        append_msg(&store, "assistant", "checkpoint ready");
        let upstream = spawn_upstream(completion("pong", json!({})));
        let mut cfg = config_for(&upstream.base_url, IO_TIMEOUT);
        cfg.targets.insert(
            "claude".into(),
            HarnessTarget {
                kind: HarnessTargetKind::OpenAiCompatibleLocal,
                base_url: upstream.base_url.clone(),
                model: Some("claude-opus-5-6".into()),
            },
        );
        let service = Arc::new(HarnessService::from_config(cfg));
        let sessions = SessionService::without_runner(store);
        let req = serde_json::to_vec(&json!({
            "target": "claude",
            "model": "claude-opus-5-6",
            "prompt": "continue",
            "thread_id": ID,
            "used_tokens": 100_000,
            "model_max_tokens": 200_000,
        }))
        .unwrap();
        let resp = post_with_sessions(&service, Some(&sessions), &req);
        assert_eq!(
            resp.status,
            200,
            "case={label} body={}",
            String::from_utf8_lossy(&resp.body)
        );
    }
}

#[test]
fn fallback_path_compaction_does_not_trigger_false_blocked_in_doctor() {
    let dir = temp_sessions_dir("fallback-compact-doctor");
    let state = dir.join("daemon");
    let home = dir.join("home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&home).unwrap();
    let store = ThreadStore::open(&state).unwrap();
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: false,
        auto_compact_threshold_tokens: Some(4_000),
        ..Default::default()
    };
    store
        .set_context_policy_checked(policy, Some(&home), true)
        .unwrap();
    let original = format!("early goal {}", "keep working ".repeat(400));
    append_msg(&store, "user", &original);
    for _ in 0..5 {
        append_msg(&store, "assistant", "progress update");
    }
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions = SessionService::without_runner(store.clone());
    let req = serde_json::to_vec(&json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "continue",
        "thread_id": ID,
        "used_tokens": 8_500,
    }))
    .unwrap();
    let resp = post_with_sessions(&service, Some(&sessions), &req);
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["context_action"], "compact");

    // Profile now records verified AutoCompact snapshot receipt -> doctor never reports Blocked.
    let key = ThreadKey::parse(ID).unwrap();
    store
        .update_thread_runtime(&key, Utc::now(), |rt| {
            rt.observed_tokens = Some(8_500);
            rt.token_source = crate::threads::profile::TokenSource::Reported;
        })
        .unwrap();
    let profile = store.thread_profile(&key).unwrap();
    assert!(profile.runtime.last_compact.is_some());
    assert!(profile.runtime.last_compact_snapshot.is_some());
    assert!(profile.runtime.last_compact_snapshot_sha.is_some());
    assert_eq!(profile.runtime.last_bookmark_warning, None);

    let paths = ContextPrecedencePaths::discover(Some(&dir), Some(&state), Some(&home), true);
    let report = evaluate_from_paths(&paths, Utc::now());
    assert_eq!(report.state, PrecedenceState::Ok, "{report:?}");

    // Fallback-path compaction with no assistant message (bookmark_available = false) has no
    // snapshot, so doctor reports it.
    let dir2 = temp_sessions_dir("fallback-compact-no-asst");
    let state2 = dir2.join("daemon");
    let home2 = dir2.join("home");
    fs::create_dir_all(&state2).unwrap();
    fs::create_dir_all(&home2).unwrap();
    let store2 = ThreadStore::open(&state2).unwrap();
    store2
        .set_context_policy_checked(
            ContextPolicy {
                auto_compact_enabled: true,
                auto_clear_enabled: false,
                auto_compact_threshold_tokens: Some(4_000),
                ..Default::default()
            },
            Some(&home2),
            true,
        )
        .unwrap();
    for i in 0..6 {
        append_msg(&store2, "user", &format!("user turn {i} {}", "work ".repeat(120)));
    }
    let service2 = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let sessions2 = SessionService::without_runner(store2);
    let resp2 = post_with_sessions(&service2, Some(&sessions2), &req);
    assert_eq!(resp2.status, 200, "{}", String::from_utf8_lossy(&resp2.body));
    let paths2 = ContextPrecedencePaths::discover(Some(&dir2), Some(&state2), Some(&home2), true);
    let report2 = evaluate_from_paths(&paths2, Utc::now());
    assert_eq!(report2.state, PrecedenceState::Blocked, "{report2:?}");
    assert!(report2
        .findings
        .iter()
        .any(|f| f.reason == "compaction_without_verified_snapshot"));
}

/// Post one prompt to a local model whose thread has enough history to compact.
fn fallback_action(
    policy: ContextPolicy,
    prepare: impl FnOnce(&ThreadStore, &std::path::Path),
    extra: Value,
) -> (u16, Value) {
    fallback_run(policy, prepare, extra).0
}

/// [`fallback_action`], also returning the thread store for state checks.
fn fallback_run(
    policy: ContextPolicy,
    prepare: impl FnOnce(&ThreadStore, &std::path::Path),
    extra: Value,
) -> ((u16, Value), ThreadStore, crate::storage::tests::TempDir) {
    let dir = crate::storage::tests::TempDir::new("fallback-blocked-clear");
    let store = ThreadStore::open(dir.path()).unwrap();
    store
        .set_context_policy_checked(policy, Some(dir.path()), true)
        .unwrap();
    append_msg(&store, "user", &format!("early goal {}", "keep working ".repeat(400)));
    for _ in 0..6 {
        append_msg(&store, "assistant", "progress update");
    }
    prepare(&store, dir.path());
    let upstream = spawn_upstream(completion("ok", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let mut req = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "continue",
        "thread_id": ID,
        "model_max_tokens": 10_000,
    });
    req.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let sessions = SessionService::without_runner(store.clone());
    let resp = post_with_sessions(&service, Some(&sessions), req.to_string().as_bytes());
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    ((resp.status, body["context_action"].clone()), store, dir)
}

fn block_with_unverifiable_checkout(store: &ThreadStore, dir: &std::path::Path) {
    let patch = json!({"bindings": {"worktree_path": dir.join("missing")}});
    store
        .patch_thread_profile(
            &ThreadKey::parse(ID).unwrap(),
            serde_json::from_value(patch).unwrap(),
            Utc::now(),
        )
        .unwrap();
}

fn block_with_live_delegate(store: &ThreadStore, _: &std::path::Path) {
    store
        .create_delegate(
            crate::threads::NewDelegate {
                id: None,
                parent_thread_id: ID.into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                worktree: None,
            },
            Utc::now(),
        )
        .unwrap();
}

#[test]
fn fallback_blocked_clear_keeps_the_compaction_backstop() {
    // 10K window: clear at 60%, compact backstop at 85%.
    let run = |prepare: fn(&ThreadStore, &std::path::Path), used: u64| {
        fallback_action(ContextPolicy::default(), prepare, json!({"used_tokens": used}))
    };
    for prepare in [block_with_unverifiable_checkout, block_with_live_delegate] {
        assert_eq!(run(prepare, 7_000), (200, json!("hold")));
        assert_eq!(run(prepare, 8_600), (200, json!("compact")));
    }
    assert_eq!(run(|_, _| (), 7_000), (200, json!("clear_with_handoff")));

    // The saved switch still decides whether a blocked clear may compact at all.
    let disabled = ContextPolicy {
        auto_compact_enabled: false,
        ..Default::default()
    };
    let used = json!({"used_tokens": 8_600});
    assert_eq!(
        fallback_action(disabled, block_with_live_delegate, used),
        (200, json!("hold"))
    );
}

#[test]
fn small_selected_window_compacts_only_when_its_clear_is_blocked() {
    let policy = ContextPolicy {
        auto_select_window: Some(true),
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    let run = |policy: &ContextPolicy, prepare: fn(&ThreadStore, &std::path::Path), used: u64| {
        let extra = json!({
            "model_max_tokens": 200_000, "task": "quick", "effort": "low", "used_tokens": used
        });
        fallback_action(policy.clone(), prepare, extra)
    };
    assert_eq!(run(&policy, |_, _| (), 26_000), (200, json!("clear_with_handoff")));
    assert_eq!(run(&policy, block_with_live_delegate, 20_000), (200, json!("hold")));
    assert_eq!(run(&policy, block_with_live_delegate, 26_000), (200, json!("compact")));
    // Clearing without a saved bookmark is not allowed, so compaction stays the backstop.
    let no_bookmark = ContextPolicy {
        auto_bookmark_enabled: false,
        ..policy
    };
    assert_eq!(run(&no_bookmark, |_, _| (), 26_000), (200, json!("compact")));

    // Bookmarks are off: that compaction writes no bookmark or mirror and keeps an older one.
    let mirror_dir = crate::storage::tests::TempDir::new("bookmarks-off-mirror");
    let mirror = mirror_dir.path().join("mirror.md");
    let off = ContextPolicy {
        custom_bookmark_md_path: Some(mirror.display().to_string()),
        ..no_bookmark
    };
    let key = ThreadKey::parse(ID).unwrap();
    let extra = json!({
        "model_max_tokens": 200_000, "task": "quick", "effort": "low", "used_tokens": 26_000
    });
    let (resp, store, _dir) = fallback_run(off.clone(), |_, _| (), extra.clone());
    assert_eq!(resp, (200, json!("compact")));
    assert!(store.load_bookmark(&key).unwrap().is_none());
    assert!(!mirror.exists());

    let mut saved = None;
    let (resp, store, _dir) = fallback_run(
        off,
        |store, _| {
            saved = Some(save_old_bookmark(store, BookmarkSource::AutoCompact));
            fs::remove_file(&mirror).unwrap();
        },
        extra,
    );
    assert_eq!(resp, (200, json!("compact")));
    let kept = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(Some(kept.bookmark.content_sha256), saved);
    assert!(!mirror.exists());
}

#[test]
fn reviewed_model_compaction_writes_no_bookmark_when_bookmarks_are_off() {
    let dir = crate::storage::tests::TempDir::new("reviewed-bookmarks-off");
    let store = ThreadStore::open(dir.path()).unwrap();
    let mirror = dir.path().join("mirror.md");
    let policy = ContextPolicy {
        auto_bookmark_enabled: false,
        custom_bookmark_md_path: Some(mirror.display().to_string()),
        ..Default::default()
    };
    store
        .set_context_policy_checked(policy, Some(dir.path()), true)
        .unwrap();
    for i in 0..6 {
        append_msg(&store, "user", &format!("turn {i} {}", "keep working ".repeat(120)));
        append_msg(&store, "assistant", "progress update");
    }
    block_with_live_delegate(&store, dir.path());
    let input = PromptBody {
        target: "claude".into(),
        model: "claude-opus-5-6".into(),
        model_max_tokens: Some(200_000),
        used_tokens: Some(180_000),
        ..Default::default()
    };
    let assembly = assemble_thread_messages(
        &store.get_thread(ID).unwrap(),
        None,
        "continue".into(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &store.context_policy().unwrap(),
        &store,
        Utc::now(),
    )
    .map_err(|r| String::from_utf8_lossy(&r.body).into_owned())
    .unwrap();
    assert_eq!(assembly.action, "compact");
    assembly
        .projection
        .unwrap()
        .commit(&store)
        .map_err(|r| r.status)
        .unwrap();

    let key = ThreadKey::parse(ID).unwrap();
    let runtime = store.thread_profile(&key).unwrap().runtime;
    assert!(runtime.last_compact.is_some());
    assert_eq!(runtime.last_bookmark_warning, None);
    assert!(store.load_bookmark(&key).unwrap().is_none());
    assert!(!mirror.exists());
}

/// Save a bookmark with goals and a next step, dated outside the snapshot reuse window.
fn save_old_bookmark(store: &ThreadStore, source: BookmarkSource) -> String {
    store
        .save_bookmark(
            &ThreadKey::parse(ID).unwrap(),
            BookmarkInput {
                source,
                summary: "saved by hand".into(),
                message_id: None,
                active_goals: vec!["SAVED-GOAL ship the fix".into()],
                pending_tasks: vec![],
                open_files: vec![],
                key_decisions: vec![],
                next_step: Some("SAVED-STEP run the tests".into()),
                generation: None,
            },
            Utc::now() - chrono::Duration::minutes(11),
        )
        .unwrap()
        .bookmark
        .content_sha256
}

#[test]
fn backstop_compaction_never_replaces_a_saved_bookmark_awaiting_restore() {
    let dir = crate::storage::tests::TempDir::new("saved-bookmark-backstop");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: false,
        auto_compact_threshold_tokens: Some(4_000),
        ..Default::default()
    };
    store
        .set_context_policy_checked(policy, Some(dir.path()), true)
        .unwrap();
    append_msg(&store, "user", &format!("early goal {}", "keep working ".repeat(400)));
    for _ in 0..5 {
        append_msg(&store, "assistant", "progress update");
    }
    let sha = save_old_bookmark(&store, BookmarkSource::Manual);
    let key = ThreadKey::parse(ID).unwrap();
    let sessions = SessionService::without_runner(store.clone());
    let req = serde_json::to_vec(&json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "continue",
        "thread_id": ID,
        "used_tokens": 8_500,
    }))
    .unwrap();
    let post = |upstream: &MockUpstream| {
        let service = Arc::new(HarnessService::from_config(config_for(
            &upstream.base_url,
            IO_TIMEOUT,
        )));
        post_with_sessions(&service, Some(&sessions), &req)
    };

    let failing = spawn_upstream(Upstream::Reply {
        status: 500,
        body: "{}".into(),
    });
    assert_ne!(post(&failing).status, 200);
    let runtime = store.thread_profile(&key).unwrap().runtime;
    assert!(runtime.last_compact.is_some());
    assert_eq!(runtime.last_restore_sha, None);
    let kept = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(kept.bookmark.content_sha256, sha);

    let working = spawn_upstream(completion("ok", json!({})));
    let resp = post(&working);
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let sent: String = working
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, body)| String::from_utf8_lossy(body).into_owned())
        .collect();
    assert!(sent.contains("SAVED-GOAL") && sent.contains("SAVED-STEP"), "{sent}");
    let runtime = store.thread_profile(&key).unwrap().runtime;
    assert_eq!(runtime.last_restore_sha.as_deref(), Some(sha.as_str()));
}

#[test]
fn lifecycle_route_matches_the_prompt_path_for_a_small_selected_window() {
    let dir = crate::storage::tests::TempDir::new("route-matches-prompt");
    let store = ThreadStore::open(dir.path()).unwrap();
    let policy = ContextPolicy {
        auto_select_window: Some(true),
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    store
        .set_context_policy_checked(policy, Some(dir.path()), true)
        .unwrap();
    append_msg(&store, "user", &format!("early goal {}", "keep working ".repeat(400)));
    for _ in 0..6 {
        append_msg(&store, "assistant", "progress update");
    }
    block_with_live_delegate(&store, dir.path());
    let input = PromptBody {
        target: "claude".into(),
        model: "claude-opus-5-6".into(),
        model_max_tokens: Some(200_000),
        used_tokens: Some(26_000),
        task: serde_json::from_value(json!("quick")).unwrap(),
        effort: serde_json::from_value(json!("low")).unwrap(),
        ..Default::default()
    };
    let prompt = assemble_thread_messages(
        &store.get_thread(ID).unwrap(),
        None,
        "continue".into(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &store.context_policy().unwrap(),
        &store,
        Utc::now(),
    )
    .map_err(|r| String::from_utf8_lossy(&r.body).into_owned())
    .unwrap();
    assert_eq!(prompt.action, "compact");

    let body = json!({
        "provider": "claude",
        "model": "claude-opus-5-6",
        "context_window": 200_000,
        "current_tokens": 26_000,
        "task_profile": "quick",
        "effort": "low",
        "live_subagent_wait": true,
        "bookmark_unavailable": false,
    })
    .to_string();
    let raw = format!(
        "POST /v1/threads/{ID}/lifecycle/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let auth = BearerToken::new(TOKEN).unwrap();
    let sessions = SessionService::without_runner(store);
    let resp = crate::http::route_with_sessions(
        raw.as_bytes(),
        &snap,
        Some(&sessions),
        Some(&auth),
        Utc::now(),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let result: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(result["decision"], "compact", "{result}");
}

#[test]
fn fallback_restore_that_cannot_fit_defers_then_compacts() {
    let dir = crate::storage::tests::TempDir::new("fallback-oversized-restore");
    let store = ThreadStore::open(dir.path()).unwrap();
    append_msg(&store, "user", &format!("early goal {}", "keep working ".repeat(400)));
    for _ in 0..6 {
        append_msg(&store, "assistant", "progress update");
    }
    let thread = store.get_thread(ID).unwrap();
    let policy = store.context_policy().unwrap();
    // 10K window, 6K clear limit, 8.5K backstop.
    let assemble = |frozen_tokens, used| {
        let input = PromptBody {
            target: "local".into(),
            model: "local-model".into(),
            model_max_tokens: Some(10_000),
            used_tokens: Some(used),
            frozen_tokens,
            ..Default::default()
        };
        assemble_thread_messages(
            &thread,
            None,
            "continue".into(),
            DEFAULT_THREAD_CONTEXT_BYTES,
            &input,
            &policy,
            &store,
            Utc::now(),
        )
        .map(|assembly| assembly.action)
        .map_err(|r| String::from_utf8_lossy(&r.body).into_owned())
    };
    assert_eq!(assemble(1_000, 7_000), Ok("clear_with_handoff"));
    // A protected prefix just under the limit leaves no room for the handoff.
    assert_eq!(assemble(5_990, 7_000), Ok("hold"));
    assert_eq!(assemble(5_990, 8_600), Ok("compact"));
}

#[test]
fn fallback_clear_without_a_complete_reply_reaches_the_compaction_backstop() {
    // 10K window: clear at 60%, compact backstop at 85%.
    let run = |prepare: fn(&ThreadStore, &std::path::Path), used: u64| {
        fallback_action(ContextPolicy::default(), prepare, json!({"used_tokens": used}))
    };
    let interrupted = |store: &ThreadStore, _: &std::path::Path| {
        store
            .append_message(
                ID,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content: "half an ans".into(),
                    finish_reason: None,
                    partial: true,
                },
                Utc::now(),
            )
            .unwrap();
    };
    let blank = |store: &ThreadStore, _: &std::path::Path| append_msg(store, "assistant", "  ");
    for prepare in [interrupted, blank] {
        assert_eq!(run(prepare, 7_000), (200, json!("hold")));
        for used in [8_600, 9_000] {
            assert_eq!(run(prepare, used), (200, json!("compact")));
        }
        let (_, store, _dir) =
            fallback_run(ContextPolicy::default(), prepare, json!({"used_tokens": 8_600}));
        let key = ThreadKey::parse(ID).unwrap();
        let runtime = store.thread_profile(&key).unwrap().runtime;
        assert_eq!(
            runtime.last_bookmark_warning.as_deref(),
            Some("snapshot_failed_backstop_alert")
        );
    }

    // With no reply at all there is nothing to hand off. The caller is told so until compaction
    // can take over, and is always told when compaction is switched off.
    let user_only = |auto_compact_enabled: bool, used: u64| {
        let dir = crate::storage::tests::TempDir::new("fallback-user-only");
        let store = ThreadStore::open(dir.path()).unwrap();
        for i in 0..8 {
            append_msg(&store, "user", &format!("turn {i} {}", "keep working ".repeat(120)));
        }
        let thread = store.get_thread(ID).unwrap();
        let policy = ContextPolicy {
            auto_compact_enabled,
            ..Default::default()
        };
        let input = PromptBody {
            target: "local".into(),
            model: "local-model".into(),
            model_max_tokens: Some(10_000),
            used_tokens: Some(used),
            ..Default::default()
        };
        assemble_thread_messages(
            &thread,
            None,
            "continue".into(),
            DEFAULT_THREAD_CONTEXT_BYTES,
            &input,
            &policy,
            &store,
            Utc::now(),
        )
        .map(|assembly| assembly.action)
        .map_err(|response| response.status)
    };
    assert_eq!(user_only(true, 7_000), Err(409));
    assert_eq!(user_only(true, 8_600), Ok("compact"));
    assert_eq!(user_only(true, 9_000), Ok("compact"));
    assert_eq!(user_only(false, 9_000), Err(409));
}

#[test]
fn skipped_compaction_is_not_recorded_as_an_unsafe_one() {
    let dir = temp_sessions_dir("skipped-compact");
    let state = dir.join("daemon");
    let home = dir.join("home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&home).unwrap();
    let store = ThreadStore::open(&state).unwrap();
    append_msg(&store, "user", "first question");
    let input = PromptBody {
        target: "claude".into(),
        model: "claude-opus-5-6".into(),
        model_max_tokens: Some(200_000),
        used_tokens: Some(180_000),
        ..Default::default()
    };
    let assembly = assemble_thread_messages(
        &store.get_thread(ID).unwrap(),
        None,
        "continue".into(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &store.context_policy().unwrap(),
        &store,
        Utc::now(),
    )
    .map_err(|r| String::from_utf8_lossy(&r.body).into_owned())
    .unwrap();
    assert_eq!(assembly.action, "compact_skipped");
    if let Some(projection) = assembly.projection {
        projection.commit(&store).map_err(|r| r.status).unwrap();
    }

    let runtime = store
        .thread_profile(&ThreadKey::parse(ID).unwrap())
        .unwrap()
        .runtime;
    assert_eq!(runtime.last_compact, None);
    assert_eq!(runtime.last_bookmark_warning, None);
    let paths = ContextPrecedencePaths::discover(Some(&dir), Some(&state), Some(&home), true);
    let report = evaluate_from_paths(&paths, Utc::now());
    assert_ne!(report.state, PrecedenceState::Blocked, "{report:?}");
}

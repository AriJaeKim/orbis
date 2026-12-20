use super::*;
use crate::{
    context_policy::ContextPolicy,
    model_registry::{Capabilities, MIN_SAMPLES, Observation},
    threads::{MAIN_CONSOLE_THREAD_ID as ID, NewMessage, ThreadStore},
};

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
    store.patch_thread_profile(&key, patch, chrono::Utc::now()).unwrap();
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
    let sessions = SessionService::without_runner(store);
    let post = |n| post_with_sessions(&service, Some(&sessions), &body(n));
    assert_eq!(action(post(8499)), "hold");
    assert!(
        upstream_messages(&upstream, 0)
            .iter()
            .any(|m| m["content"] == original)
    );
    assert_eq!(action(post(8500)), "compact");
    let compact = upstream_messages(&upstream, 1);
    assert!(!compact.iter().any(|m| m["content"] == original));
    assert!(
        compact
            .iter()
            .any(|m| m["content"].as_str().unwrap().contains("early goal"))
    );
    assert!(sessions.get_thread(ID).unwrap().clear_events.is_empty());
    assert_eq!(action(post(9500)), "clear_with_handoff");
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
fn oversized_pin_is_skipped_with_policy_off_but_blocks_an_unsafe_clear() {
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
    assert_eq!(action(post()), "hold");
    assert_eq!(
        upstream_messages(&upstream, 0),
        vec![
            json!({"role":"assistant","content":"recent work"}),
            json!({"role":"user","content":"continue"}),
        ]
    );
    store.set_context_policy(policy()).unwrap();
    let blocked = post();
    assert_eq!(blocked.status, 400);
    assert!(String::from_utf8_lossy(&blocked.body).contains("protected_context_too_large"));
    assert!(
        store
            .get_thread(&thread.id)
            .unwrap()
            .clear_events
            .is_empty()
    );
    assert_eq!(upstream.requests.lock().unwrap().len(), 1);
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
        context::resolve_policy(p, i, &store.registry)
            .0
            .auto_compact_threshold_tokens
    };
    let mut p = policy();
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

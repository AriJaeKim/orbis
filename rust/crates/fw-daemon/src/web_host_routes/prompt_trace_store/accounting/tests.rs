use super::*;
use crate::http::{BearerToken, LoopbackServer, Snapshot};
use crate::threads::{NewThread, ThreadStore};

const MODEL: &str = "claude-sonnet-4-5";

/// Replies "saved" and reports the next scripted usage. `tool` marks a tool call.
struct Scripted {
    trace: Arc<PromptTraceStore>,
    turns: Mutex<VecDeque<(Value, bool)>>,
}

impl PromptExecutor for Scripted {
    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let (usage, tool) = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted turn");
        let id = request.prompt_id.as_deref().expect("prompt_id");
        self.trace.push_event(
            id,
            PromptTraceEvent::new("status", "Run", "", "running", 0)
                .with_execution(json!({"provider": request.provider})),
        );
        if tool {
            self.trace.push_event(
                id,
                PromptTraceEvent::new("tool_call", "Read", "", "running", 0),
            );
        }
        self.trace.push_event(
            id,
            PromptTraceEvent::new("done", "Done", "", "ok", 0)
                .with_execution(json!({"usage": usage})),
        );
        Ok(PromptExecutionOutput {
            reply: "saved".into(),
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_default(),
            latency_ms: Some(1),
        })
    }
}

fn setup(label: &str, turns: Vec<(Value, bool)>) -> WebHostConfig {
    let root = crate::storage::tests::temp_root(&format!("fw-prompt-accounting-{label}"));
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("thr_chat".into()),
                title: "hello".into(),
                provider: "claude".into(),
                model: MODEL.into(),
                project_id: None,
            },
            Utc::now(),
        )
        .unwrap();
    let config = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)));
    let trace = Arc::clone(&config.prompt_trace_store);
    config.with_prompt_executor(Arc::new(Scripted {
        trace,
        turns: Mutex::new(turns.into()),
    }))
}

fn send(config: &WebHostConfig, prompt: &str, id: &str) -> Value {
    let providers = json!({"claude": {"enabled": true, "models": [MODEL]}});
    let status = json!({});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let body = json!({
        "prompt": prompt, "thread_id": "thr_chat", "record_in_thread": true, "provider": "claude", "prompt_id": id,
    })
    .to_string();
    let response = respond_api_prompt(None, body.as_bytes(), &snap, Some(config), Utc::now());
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    trace(config, id)
}

fn trace(config: &WebHostConfig, id: &str) -> Value {
    let response = respond_prompt_trace(Some(&format!("id={id}")), Some(config));
    serde_json::from_slice(&response.body).unwrap()
}

fn claude(input: u64, read: u64, creation: u64) -> Value {
    json!({
        "input_tokens": input, "cache_read_input_tokens": read,
        "cache_creation_input_tokens": creation, "output_tokens": 3,
    })
}

fn request(history: Vec<ChatMessage>, prompt: &str) -> ResolvedPromptRequest {
    ResolvedPromptRequest {
        prompt: prompt.into(),
        provider: "claude".into(),
        model: Some(MODEL.into()),
        project: None,
        history,
        attachments: vec![],
        prompt_id: None,
        effort: None,
        permission_mode: None,
        agy_mode: Default::default(),
    }
}

fn completed<'a>(request: &'a ResolvedPromptRequest, thread: &'a str) -> CompletedPrompt<'a> {
    CompletedPrompt {
        thread_id: Some(thread),
        request,
        provider: "claude",
        model: MODEL,
        sent_as_prepared: true,
    }
}

/// An entry with usage, as an executor leaves it.
fn with_usage(store: &PromptTraceStore, id: &str, usage: Value) {
    store.push_event(
        id,
        PromptTraceEvent::new("done", "Done", "", "ok", 0)
            .with_execution(json!({"provider": "claude", "usage": usage})),
    );
}

#[test]
fn prompt_trace_names_the_question_that_lost_its_per_turn_text() {
    const NOTE: &str =
        "\n\nWorkspace context: FW and Fleet Watch refer to this Fleet Watch workspace.";
    let config = setup(
        "thread",
        vec![
            (claude(5, 0, 9_000), false),
            (claude(7, 9_005, 20), false),
            (claude(7, 9_032, 20), false),
        ],
    );
    let first = send(&config, "first private question", "p1");
    assert_eq!(
        first["cache_divergence"],
        json!({
            "divergence_reason": "no_baseline", "first_diverged_kind": null,
            "first_diverged_index": null, "preserved_prefix_pieces": null, "total_pieces": 1,
        })
    );
    assert_eq!(first["usage_anchor"]["anchored"], true);
    assert_eq!(first["usage_anchor"]["estimate_basis"], "local");
    assert_eq!(first["usage_anchor"]["provider_prompt_tokens"], 9_005);

    // History keeps the question without the note that was sent with it.
    let second = send(&config, "second private question", "p2");
    let third = send(&config, "third private question", "p3");
    for (payload, index, total) in [(&second, 0, 3), (&third, 2, 5)] {
        assert_eq!(
            payload["cache_divergence"],
            json!({
                "divergence_reason": "content_changed", "first_diverged_kind": "history_prefix",
                "first_diverged_index": index, "preserved_prefix_pieces": index, "total_pieces": total,
            })
        );
        assert!(!payload["cache_divergence"].to_string().contains("private"));
        assert!(!payload["usage_anchor"].to_string().contains("private"));
    }
    let sent = |text: &str| estimate_text_tokens(&format!("{text}{NOTE}"));
    let estimated = 9_005 - sent("first private question")
        + estimate_text_tokens("first private question")
        + estimate_text_tokens("saved")
        + sent("second private question");
    let anchor = &second["usage_anchor"];
    assert_eq!(anchor["estimate_basis"], "adjusted_anchor");
    assert_eq!(anchor["estimated_tokens"], estimated);
    assert_eq!(anchor["anchor_drift_tokens"], 9_032 - estimated as i64);
    assert_eq!(anchor["cache_read_input_tokens"], 9_005);
}

#[test]
fn prompt_trace_store_anchors_an_unchanged_prefix_exactly() {
    let store = PromptTraceStore::new();
    with_usage(&store, "p1", claude(5, 0, 995));
    store.record_accounting(Some("p1"), &completed(&request(vec![], "one"), "t"));
    let next = request(
        vec![ChatMessage::user("one"), ChatMessage::assistant("ok")],
        "two",
    );
    with_usage(&store, "p2", json!({}));
    store.record_accounting(Some("p2"), &completed(&next, "t"));
    let result = serde_json::to_value(store.snapshot("p2", None).accounting.unwrap()).unwrap();
    assert_eq!(
        result["cache_divergence"]["divergence_reason"],
        "prefix_preserved"
    );
    assert_eq!(result["cache_divergence"]["preserved_prefix_pieces"], 1);
    assert_eq!(result["usage_anchor"]["estimate_basis"], "previous_anchor");
    assert_eq!(
        result["usage_anchor"]["estimated_tokens"],
        1_000 + estimate_text_tokens("ok") + estimate_text_tokens("two")
    );
}

#[test]
fn prompt_trace_reports_unknown_for_missing_usage_and_tool_turns() {
    let config = setup(
        "unknown",
        vec![
            (json!({"output_tokens": 3}), false),
            (claude(5, 5, 5), true),
        ],
    );
    for (id, reason) in [("p1", "usage_unavailable"), ("p2", "multiple_requests")] {
        let anchor = &send(&config, "question", id)["usage_anchor"];
        assert_eq!(anchor["status"], "unknown");
        assert_eq!(anchor["anchored"], false);
        assert_eq!(anchor["unknown_reason"], reason);
        for field in [
            "provider_prompt_tokens",
            "anchor_drift_tokens",
            "anchor_drift_ratio",
        ] {
            assert_eq!(anchor.get(field), Some(&Value::Null), "{field}");
        }
    }
}

#[test]
fn prompt_trace_without_accounting_keeps_its_existing_fields() {
    let config = WebHostConfig::new();
    config
        .prompt_trace_store
        .push_event("p1", PromptTraceEvent::new("done", "Done", "", "ok", 0));
    for payload in [trace(&config, "p1"), trace(&config, "absent")] {
        assert!(payload.get("cache_divergence").is_none() && payload.get("usage_anchor").is_none());
    }
    assert_eq!(config.prompt_trace_store.usage_anchor_summary(), None);
}

#[test]
fn pieces_name_the_frozen_core_and_other_system_messages() {
    let store = PromptTraceStore::new();
    let kind = |id: &str, request: &ResolvedPromptRequest| {
        with_usage(&store, id, json!({}));
        store.record_accounting(Some(id), &completed(request, "t"));
        let result = store
            .snapshot(id, None)
            .accounting
            .unwrap()
            .cache_divergence;
        (result.first_diverged_kind, result.first_diverged_index)
    };
    let core = "Orbis frozen project context v1rules\nEnd frozen project context\n\n";
    assert!(crate::frozen_context::reserved(core));
    let history = |core: &str, note: &str, old: &str| {
        vec![
            ChatMessage::system(core),
            ChatMessage::system(note),
            ChatMessage::user(old),
        ]
    };
    kind("p0", &request(history(core, "note", "old"), "new"));
    let edited = core.replace("rules", "other rules");
    assert_eq!(
        kind("p1", &request(history(&edited, "note", "old"), "new")),
        (Some(PieceKind::System), Some(0))
    );
    assert_eq!(
        kind("p2", &request(history(&edited, "edit", "old"), "new")),
        (Some(PieceKind::Context), Some(1))
    );
    assert_eq!(
        kind("p3", &request(history(&edited, "edit", "edit"), "new")),
        (Some(PieceKind::HistoryPrefix), Some(2))
    );
    assert_eq!(
        kind("p4", &request(history(&edited, "edit", "edit"), "edit")),
        (Some(PieceKind::MessageIndex), Some(3))
    );
}

#[test]
fn rewritten_or_attached_prompts_are_untracked_and_drop_the_baseline() {
    let store = PromptTraceStore::new();
    let plain = request(vec![], "one");
    let mut attached = request(vec![], "one");
    attached.attachments.push("image.png".into());
    let mut rewritten = completed(&plain, "t");
    rewritten.sent_as_prepared = false;
    for skipped in [completed(&attached, "t"), rewritten] {
        store.record_accounting(None, &completed(&plain, "t"));
        assert_eq!(store.inner.lock().unwrap().baselines.len(), 1);
        with_usage(&store, "p1", claude(1, 1, 1));
        store.record_accounting(Some("p1"), &skipped);
        assert!(store.snapshot("p1", None).accounting.is_none());
        assert!(store.inner.lock().unwrap().baselines.is_empty());
    }
}

#[test]
fn baselines_are_bounded_and_evict_the_oldest_thread() {
    let store = PromptTraceStore::new();
    let prompt = request(vec![], "one");
    for n in 0..=MAX_BASELINE_THREADS {
        store.record_accounting(None, &completed(&prompt, &format!("t{n}")));
    }
    let inner = store.inner.lock().unwrap();
    assert_eq!(inner.baselines.len(), MAX_BASELINE_THREADS);
    assert!(!inner.baselines.contains_key("t0") && inner.baselines.contains_key("t1"));
    assert!(!format!("{inner:?}").contains("digest"));
    drop(inner);
    assert!(pieces(&request(vec![ChatMessage::user("x"); MAX_PIECES], "one")).is_none());
}

#[test]
fn provider_counters_follow_each_cache_convention() {
    for (provider, usage, expected) in [
        ("claude", claude(5, 90, 5), Some(100)),
        // Without cache counters, Claude's total is not known.
        ("claude", json!({"input_tokens": 5}), None),
        (
            "codex",
            json!({"input_tokens": 100, "cached_input_tokens": 90}),
            Some(100),
        ),
        (
            "agy",
            json!({"input_tokens": 100, "cache_read_tokens": 90}),
            Some(100),
        ),
        (
            "openrouter",
            json!({"prompt_tokens": 100, "prompt_tokens_details": {"cached_tokens": 90}}),
            Some(100),
        ),
        ("codex", json!({}), None),
    ] {
        let (counters, accounting) = reported(provider, Some(&usage));
        assert_eq!(
            counters.prompt_tokens(accounting),
            expected,
            "{provider} {usage}"
        );
    }
    let (counters, accounting) = reported("claude", None);
    assert_eq!(counters.prompt_tokens(accounting), None);
}

#[test]
fn token_economics_adds_the_anchor_summary_only_after_a_checked_prompt() {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let config = WebHostConfig::new();
    let store = Arc::clone(&config.prompt_trace_store);
    let server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_web_host(config);
    let empty = json!({});
    let snap = Snapshot {
        status: &empty,
        providers: &empty,
    };
    let get = || {
        let request = format!(
            "GET /v1/token-economics HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        );
        let raw =
            super::super::super::tests::send_loopback_request(&server, &snap, request.as_bytes());
        assert!(raw.starts_with("HTTP/1.1 200"), "{raw}");
        serde_json::from_str::<Value>(raw.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let base = crate::token_economics::unavailable_value();
    assert_eq!(get(), base);

    let prompt = request(vec![], "one");
    with_usage(&store, "p1", json!({}));
    store.record_accounting(Some("p1"), &completed(&prompt, "t"));
    let unknown = get();
    assert_eq!(
        unknown["usage_anchor"],
        json!({
            "status": "unknown", "anchored": false, "anchored_prompts": 0, "unknown_prompts": 1,
            "estimated_tokens": null, "provider_prompt_tokens": null,
            "anchor_drift_tokens": null, "anchor_drift_ratio": null,
        })
    );

    with_usage(&store, "p2", claude(5, 0, 5));
    store.record_accounting(Some("p2"), &completed(&prompt, "t"));
    let mut known = get();
    assert_eq!(known["usage_anchor"]["anchored_prompts"], 1);
    assert_eq!(known["usage_anchor"]["provider_prompt_tokens"], 10);
    assert_eq!(
        known["usage_anchor"]["anchor_drift_tokens"],
        10 - estimate_text_tokens("one") as i64
    );
    known.as_object_mut().unwrap().remove("usage_anchor");
    assert_eq!(known, base);
}

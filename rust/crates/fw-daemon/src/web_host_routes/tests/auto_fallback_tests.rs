use super::*;

#[test]
fn post_api_prompt_auto_falls_back_to_candidate_two_and_records_trace() {
    let mut outcomes = BTreeMap::new();
    outcomes.insert(
        "claude".to_owned(),
        Err(PromptError::Backend(
            "cli_failed: token=SENTINEL_STDERR_SECRET path=/home/example".into(),
        )),
    );
    outcomes.insert("codex".to_owned(), Ok("candidate 2 reply".into()));
    let exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: false,
        vision_providers: vec!["claude", "codex"],
    });
    let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    // Claude has lower utilization (10%) than Codex (20%), so Auto picks Claude first, then falls back to Codex.
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 80.0, 80.0, json!({}));
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Summarize fallback trace",
        "provider": "auto",
        "prompt_id": "trace-fb-1"
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["provider"], "codex");
    assert_eq!(body["reply"], "candidate 2 reply");
    assert_eq!(body["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(body["attempts"][0]["provider"], "claude");
    assert_eq!(body["attempts"][0]["status"], "failed");
    assert_eq!(body["attempts"][1]["provider"], "codex");
    assert_eq!(body["attempts"][1]["status"], "ok");

    let trace_resp = route_with_web_host(
        &http_get("/v1/prompt/trace?id=trace-fb-1", ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(trace_resp.status, 200);
    let trace_json = parse_json_body(&trace_resp);
    assert_eq!(trace_json["done"], true);
    assert_eq!(trace_json["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(trace_json["attempts"][0]["provider"], "claude");
    assert_eq!(trace_json["attempts"][0]["status"], "failed");
    assert_eq!(trace_json["attempts"][1]["provider"], "codex");
    assert_eq!(trace_json["attempts"][1]["status"], "ok");
    let raw_trace = String::from_utf8(trace_resp.body).unwrap();
    assert!(!raw_trace.contains("SENTINEL_STDERR_SECRET"), "{raw_trace}");
    assert!(raw_trace.contains("Fallback to codex"), "{raw_trace}");
    assert!(raw_trace.contains("Fallback succeeded (codex)"), "{raw_trace}");

    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "claude");
    assert_eq!(calls[1].0, "codex");
}

#[test]
fn post_api_prompt_auto_caps_attempts_and_respects_hold_and_burn_mode() {
    // 1. Respects hold gate and burn mode ordering:
    //    claude is on hold (never called even at 5% quota);
    //    codex is in burn mode (tried before lower-util antigravity at 10%);
    //    when codex times out, falls back to antigravity.
    let mut outcomes = BTreeMap::new();
    outcomes.insert("claude".to_owned(), Ok("held-must-not-run".into()));
    outcomes.insert("codex".to_owned(), Err(PromptError::Timeout("cli_timeout".into())));
    outcomes.insert("antigravity".to_owned(), Ok("antigravity fallback ok".into()));
    let exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: false,
        vision_providers: vec!["claude", "codex", "antigravity"],
    });
    let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    let status = quota_status_with_meters(
        5.0,
        5.0,
        50.0,
        50.0,
        10.0,
        10.0,
        json!({ "claude": "hold", "codex": "burn" }),
    );
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": false }
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Check burn and hold ordering",
        "provider": "auto",
        "prompt_id": "trace-burn-hold"
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["provider"], "antigravity");
    assert_eq!(body["reply"], "antigravity fallback ok");
    let calls = exec.calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
        vec!["codex", "antigravity"]
    );
    drop(calls);

    // 2. Cap fallback attempts at MAX_AUTO_FALLBACK_CANDIDATES (3):
    //    loopback ("auto") + claude + codex all fail -> stops at 3 attempts even though antigravity is eligible.
    let mut cap_outcomes = BTreeMap::new();
    cap_outcomes.insert("auto".to_owned(), Err(PromptError::Unavailable("loopback down".into())));
    cap_outcomes.insert("claude".to_owned(), Err(PromptError::QuotaExhausted("429".into())));
    cap_outcomes.insert("codex".to_owned(), Err(PromptError::Timeout("timeout".into())));
    cap_outcomes.insert("antigravity".to_owned(), Ok("4th-must-not-run".into()));
    let cap_exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(cap_outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: true,
        vision_providers: vec!["claude", "codex", "antigravity"],
    });
    let cap_cfg = WebHostConfig::new().with_prompt_executor(cap_exec.clone());
    let cap_status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
    let cap_snap = Snapshot {
        status: &cap_status.into(),
        providers: &providers,
    };
    let cap_payload = serde_json::to_vec(&json!({
        "prompt": "Check cap",
        "provider": "auto",
        "prompt_id": "trace-cap-3"
    }))
    .unwrap();
    let cap_resp = route_with_web_host(&http_post("/v1/prompt", &cap_payload, ""), &cap_snap, &cap_cfg, None, fixed_now());
    assert_eq!(cap_resp.status, 504);
    assert_eq!(cap_exec.calls.lock().unwrap().len(), MAX_AUTO_FALLBACK_CANDIDATES);
    let cap_trace = cap_cfg.prompt_trace_store.snapshot("trace-cap-3", None);
    assert!(cap_trace.done);
    assert_eq!(cap_trace.attempts.len(), MAX_AUTO_FALLBACK_CANDIDATES);
}

#[test]
fn post_api_prompt_auto_image_falls_back_only_to_vision_cloud_and_fails_closed() {
    // 1. Primary vision provider fails -> falls back ONLY to second vision provider, never local/Colab.
    let mut outcomes = BTreeMap::new();
    outcomes.insert("claude".to_owned(), Err(PromptError::Backend("cli_failed_exit_1".into())));
    outcomes.insert("codex".to_owned(), Ok("vision codex reply".into()));
    outcomes.insert("auto".to_owned(), Ok("local-must-never-run".into()));
    let exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: true,
        vision_providers: vec!["claude", "codex"],
    });
    let uploads = temp_dir("auto-image-fallback");
    let cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_uploads_dir(&uploads);
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 5.0, 5.0, json!({}));
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": true }
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Describe screenshot",
        "provider": "auto",
        "prompt_id": "trace-vision-fb",
        "attachments": [{"name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"}]
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["provider"], "codex");
    assert_eq!(body["reply"], "vision codex reply");
    let calls = exec.calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
        vec!["claude", "codex"]
    );
    drop(calls);

    // 2. All vision candidates fail -> fails closed with 503 vision_provider_unavailable (never local/Colab).
    let mut all_fail_outcomes = BTreeMap::new();
    all_fail_outcomes.insert("claude".to_owned(), Err(PromptError::Timeout("timeout".into())));
    all_fail_outcomes.insert("codex".to_owned(), Err(PromptError::Backend("cli_failed".into())));
    all_fail_outcomes.insert("auto".to_owned(), Ok("local-must-never-run".into()));
    let fail_exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(all_fail_outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: true,
        vision_providers: vec!["claude", "codex"],
    });
    let fail_cfg = WebHostConfig::new()
        .with_prompt_executor(fail_exec.clone())
        .with_uploads_dir(&uploads);
    let fail_resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &fail_cfg, None, fixed_now());
    assert_eq!(fail_resp.status, 503);
    assert_eq!(parse_json_body(&fail_resp)["error"]["code"], VISION_UNAVAILABLE_CODE);
    let fail_calls = fail_exec.calls.lock().unwrap();
    assert_eq!(
        fail_calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
        vec!["claude", "codex"]
    );
    let _ = fs::remove_dir_all(uploads);
}

#[test]
fn post_api_prompt_explicit_provider_fails_closed_without_fallback() {
    let mut outcomes = BTreeMap::new();
    outcomes.insert("claude".to_owned(), Err(PromptError::Timeout("claude_timeout".into())));
    outcomes.insert("codex".to_owned(), Ok("codex-must-not-run".into()));
    outcomes.insert("auto".to_owned(), Ok("auto-must-not-run".into()));
    let exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(outcomes),
        calls: Mutex::new(Vec::new()),
        supports_local: true,
        vision_providers: vec!["claude", "codex"],
    });
    let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": false }
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Explicit claude request",
        "provider": "claude",
        "model": "claude-sonnet-4-6"
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 504);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "prompt_timeout");
    let calls = exec.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "claude");
}

#[test]
fn post_api_prompt_attaches_redacted_bounded_rag_trace_to_response_trace_and_history() {
    use crate::dynamic_rag::{DynamicRagStage, RagHitItem, RagPolicyConfig};

    let dir = temp_dir("rag-trace-payload");
    let history_path = dir.join("prompt-history.json");
    let secret_token = ["sk", "ant", "api03", &"A".repeat(44)].join("-");
    let retriever = Arc::new(StubRagRetrieverForTrace {
        hits: vec![
            RagHitItem {
                source: "thread_rag".to_owned(),
                path_or_id: "thread:thr-spec-42".to_owned(),
                kind: "decision".to_owned(),
                score: 0.94,
                snippet: format!("Expose inline RAG trace with bearer {secret_token} redacted"),
            },
            RagHitItem {
                source: "symbol_index".to_owned(),
                path_or_id: "src/web_host_routes.rs".to_owned(),
                kind: "fn".to_owned(),
                score: 0.87,
                snippet: "build_rag_trace_payload bounds preview bytes".to_owned(),
            },
        ],
    });
    let rag_stage = Arc::new(DynamicRagStage::with_static_policy(
        RagPolicyConfig { rag_auto_inject: true, ..Default::default() },
        Some(retriever),
    ));
    let exec = Arc::new(StubPromptExecutor::new("trace reply"));
    let cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_prompt_history_path(&history_path)
        .with_dynamic_rag(rag_stage);
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true }
    });
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    let prompt_id = "trace-rag-card-1";
    let submit = |provider: &str, model: &str, id: &str| {
        let payload = serde_json::to_vec(&json!({
            "prompt": "Explain the architecture spec for web_host_routes.rs",
            "history": [{"role":"assistant", "content":"Which spec?"}],
            "provider": provider,
            "model": model,
            "mode": "engineer",
            "prompt_id": id
        })).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now())
    };
    // Only the retrieved snippets carry ML context. No request may reach Claude.
    let blocked = submit("claude", "claude-sonnet-4-6", "trace-rag-blocked");
    assert_eq!(blocked.status, 409);
    assert!(exec.recorded.lock().unwrap().is_empty());
    let resp = submit("codex", "gpt-6.3-astra", prompt_id);
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    let rag_trace = &body["rag_trace"];
    assert_eq!(rag_trace["status"], "ok");
    assert_eq!(rag_trace["hits"], 2);
    assert!(rag_trace["injected_bytes"].as_u64().unwrap_or(0) > 0);
    let items = rag_trace["items"].as_array().expect("rag_trace.items array");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["source"], "thread_rag");
    assert_eq!(items[0]["kind"], "decision");
    assert_eq!(items[0]["path_or_id"], "thread:thr-spec-42");
    assert_eq!(items[0]["score"], 0.94);
    assert!(!items[0]["snippet"].as_str().unwrap_or("").contains(&secret_token));
    assert_eq!(items[1]["source"], "symbol_index");
    assert_eq!(items[1]["kind"], "fn");
    assert_eq!(items[1]["path_or_id"], "src/web_host_routes.rs");
    let preview = body["rag_context_preview"]
        .as_str()
        .expect("rag_context_preview string");
    assert_eq!(preview, rag_trace["retrieved_context"].as_str().unwrap());
    assert!(!preview.contains(&secret_token));
    assert!(preview.len() <= MAX_TRACE_CONTEXT_PREVIEW_BYTES);

    // GET /v1/prompt/trace exposes the same redacted rag_trace + rag_context_preview.
    let trace_resp = respond_prompt_trace(Some(&format!("id={prompt_id}")), Some(&cfg));
    assert_eq!(trace_resp.status, 200);
    let trace_body = parse_json_body(&trace_resp);
    assert_eq!(trace_body["rag_trace"]["hits"], 2);
    assert_eq!(trace_body["rag_trace"]["items"].as_array().unwrap().len(), 2);
    assert!(!trace_body["rag_context_preview"]
        .as_str()
        .unwrap()
        .contains(&secret_token));

    // Persisted prompt-history.json retains rag_trace with secrets scrubbed.
    let hist_resp = respond_prompt_history(None, Some(&cfg));
    assert_eq!(hist_resp.status, 200);
    let hist_body = parse_json_body(&hist_resp);
    let hist_items = hist_body["items"].as_array().unwrap();
    assert_eq!(hist_items.len(), 1);
    assert_eq!(hist_items[0]["rag_trace"]["hits"], 2);
    assert!(!hist_items[0]["rag_trace"]["retrieved_context"]
        .as_str()
        .unwrap()
        .contains(&secret_token));

    // Trivial prompt skips RAG cleanly without fabricating items or context preview.
    let trivial_payload = serde_json::to_vec(&json!({
        "prompt": "hi",
        "provider": "claude",
        "model": "claude-sonnet-4-6",
        "mode": "engineer"
    }))
    .unwrap();
    let trivial_resp = route_with_web_host(
        &http_post("/v1/prompt", &trivial_payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(trivial_resp.status, 200);
    let trivial_body = parse_json_body(&trivial_resp);
    assert_eq!(trivial_body["rag_trace"]["status"], "skipped");
    assert_eq!(trivial_body["rag_trace"]["engine"], "none");
    assert_eq!(trivial_body["rag_trace"]["hits"], 0);
    assert_eq!(trivial_body["rag_trace"]["injected_bytes"], 0);
    assert!(trivial_body.get("rag_context_preview").is_none());
    assert!(trivial_body["rag_trace"].get("items").is_none());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn build_rag_trace_payload_bounds_context_preview_to_named_constant() {
    let oversized_snippet = "x".repeat(MAX_TRACE_CONTEXT_PREVIEW_BYTES + 1_024);
    let base_prompt = "Check oversized RAG context";
    let post_prompt = format!(
        "{base_prompt}{RAG_TAIL_MARKER_BEGIN}engine=hybrid\n- [docs/spec] docs/guide.md (score=0.91): {oversized_snippet}\n{RAG_TAIL_MARKER_END}"
    );
    let record = RagTraceRecord {
        retrieval_receipt: Default::default(),
        rag_engine: "hybrid".to_owned(),
        rag_hits: 1,
        rag_latency_ms: 12,
        stage_timings: RagStageTimings {
            lexical_ms: Some(7),
            vector_ms: Some(3),
            fusion_ms: Some(0),
            total_ms: Some(11),
            vector_mode: Some(crate::dynamic_rag::VectorMode::HybridRrf),
            vector_fallback_reason: None,
            ..Default::default()
        },
        rag_reason: "test".to_owned(),
        rag_status: "ok".to_owned(),
        rag_sources: vec!["docs:docs/guide.md".to_owned()],
        injected_bytes: post_prompt.len() - base_prompt.len(),
    };
    let payload = build_rag_trace_payload(&record, base_prompt.len(), &post_prompt);
    let mut wire = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        wire["stage_timings"],
        json!({"lexical_ms":7,"vector_ms":3,"fusion_ms":0,"total_ms":11,"vector_mode":"hybrid_rrf"})
    );
    wire.as_object_mut().unwrap().remove("stage_timings");
    let legacy: RagTracePayload = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(legacy).unwrap(), wire);
    let ctx = payload
        .retrieved_context
        .as_deref()
        .expect("bounded context preview");
    assert!(ctx.len() <= MAX_TRACE_CONTEXT_PREVIEW_BYTES);
    assert_eq!(payload.items.len(), 1);
    assert!(payload.items[0].snippet.chars().count() <= MAX_TRACE_ITEM_SNIPPET_CHARS);
}

#[test]
fn delegate_batch_wake_notice_preserves_timeout_and_pending_before_verbose_summaries() {
    let verbose_summary = "x".repeat(4_096);
    let payload = serde_json::json!({
        "batch_group_id": "grp-alpha",
        "batch_size": 3,
        "timed_out": true,
        "completed": [
            { "run_id": "run-1", "state": "completed", "summary": verbose_summary }
        ],
        "pending_run_ids": ["run-2"],
        "unregistered_count": 1,
    });
    let formatted = format_delegate_batch_wake_notice(&payload).expect("batch notice");
    let truncated = truncate_utf8_bytes(&formatted, MAX_BATCH_WAKE_NOTICE_BYTES);
    assert!(truncated.contains("group=grp-alpha"));
    assert!(truncated.contains("timed_out=true"));
    assert!(truncated.contains("completed=1/3"));
    assert!(truncated.contains("pending=[run-2]"));
    assert!(truncated.contains("unregistered=1"));
    assert!(truncated.contains("runs=[run-1:completed]"));
    assert!(truncated.len() <= MAX_BATCH_WAKE_NOTICE_BYTES);
}

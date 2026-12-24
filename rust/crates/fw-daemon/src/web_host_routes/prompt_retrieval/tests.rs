use super::*;
use crate::dynamic_rag::{
    RagEngineKind, RagHitItem, RagPolicyConfig, RagRetrievalOutcome, RagRetriever,
};
use std::sync::atomic::{AtomicBool, AtomicUsize};

const PROMPT: &str = "Explain the architecture spec for web_host_routes.rs";
const PLAIN_SNIPPET: &str = "Retrieved note about request parsing";
const RETRIEVAL_TIME_MS: u64 = 30;

/// Slow enough to measure, and refuses to run before the turn was acknowledged.
struct SlowRetriever {
    accepted: Arc<AtomicBool>,
    needs_accept: bool,
    calls: AtomicUsize,
    snippet: &'static str,
}

impl RagRetriever for SlowRetriever {
    fn retrieve(
        &self, _: RagEngineKind, _: &str, _: Option<&str>, _: usize, _: bool, _: Duration,
    ) -> RagRetrievalOutcome {
        assert_eq!(self.accepted.load(Ordering::Acquire), self.needs_accept);
        self.calls.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(RETRIEVAL_TIME_MS));
        RagRetrievalOutcome::Hits(vec![RagHitItem {
            source: "symbol_index".into(),
            path_or_id: "src/web_host_routes.rs".into(),
            kind: "fn".into(),
            score: 0.9,
            snippet: self.snippet.into(),
        }])
    }
}

/// Records each prompt, and streams one reply token like a real provider.
struct Recorder(Mutex<Vec<String>>, Arc<PromptTraceStore>);

impl PromptExecutor for Recorder {
    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.0.lock().unwrap().push(request.prompt.clone());
        if let Some(id) = &request.prompt_id {
            self.1.push_event(id, PromptTraceEvent::new("delta", "event", "done", "running", 0));
        }
        Ok(PromptExecutionOutput {
            reply: "done".into(),
            provider: request.provider.clone(),
            model: request.model.clone().unwrap_or_default(),
            latency_ms: Some(1),
        })
    }
}

struct Fixture {
    config: WebHostConfig,
    retriever: Arc<SlowRetriever>,
    executor: Arc<Recorder>,
    _root: crate::storage::tests::TempDir,
}

/// `on_accept` runs on the prompt worker, right after the 202 was written.
fn fixture(label: &str, asynchronous: bool, snippet: &'static str, on_accept: fn()) -> Fixture {
    let root = crate::storage::tests::TempDir::new(label);
    let store = ThreadStore::open(root.path()).unwrap();
    store.create_thread(crate::threads::NewThread {
        id: Some("thr_chat".into()),
        title: "Chat".into(),
        provider: "claude".into(),
        model: "claude-sonnet-4-5".into(),
        project_id: None,
    }, Utc::now()).unwrap();
    let accepted = Arc::new(AtomicBool::new(false));
    let retriever = Arc::new(SlowRetriever {
        accepted: accepted.clone(), needs_accept: asynchronous, calls: AtomicUsize::new(0), snippet,
    });
    let policy = RagPolicyConfig { rag_auto_inject: true, ..Default::default() };
    let mut config = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_dynamic_rag(Arc::new(DynamicRagStage::with_static_policy(policy, Some(retriever.clone()))));
    let executor = Arc::new(Recorder(Mutex::default(), config.prompt_trace_store.clone()));
    config = config.with_prompt_executor(executor.clone());
    config.journal = Some(Arc::new(durable_turn::Journal::open(root.path()).unwrap()));
    config.accept_prompt = Some(Arc::new(move |response| {
        assert_eq!(response.status, 202);
        assert!(!accepted.swap(true, Ordering::AcqRel), "one acknowledgement");
        on_accept();
    }));
    Fixture { config, retriever, executor, _root: root }
}

fn send(fixture: &Fixture, asynchronous: bool) -> Response {
    let body = json!({
        "prompt":PROMPT, "provider":"claude", "model":"claude-sonnet-4-5", "mode":"engineer",
        "thread_id":"thr_chat", "log_in_thread":true, "prompt_id":"p1", "async":asynchronous
    });
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}}),
    };
    respond_api_prompt(None, body.to_string().as_bytes(), &snap, Some(&fixture.config), Utc::now())
}

fn turn(fixture: &Fixture) -> Value {
    fixture.config.journal.as_ref().unwrap().lookup("p1").unwrap()
}

#[test]
fn async_turn_is_accepted_before_retrieval_and_records_its_timing() {
    let fixture = fixture("rag-after-accept", true, PLAIN_SNIPPET, || ());
    let response = send(&fixture, true);
    assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    assert_eq!(fixture.retriever.calls.load(Ordering::Relaxed), 1);
    let prompts = fixture.executor.0.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].starts_with(PROMPT) && prompts[0].contains(PLAIN_SNIPPET), "{}", prompts[0]);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["rag_trace"]["status"], "ok");

    let turn = turn(&fixture);
    assert!(turn["rag_ms"].as_u64().unwrap() >= RETRIEVAL_TIME_MS, "{turn}");
    let at = |name: &str| DateTime::parse_from_rfc3339(turn[name].as_str().unwrap_or_else(|| panic!("{name}: {turn}"))).unwrap();
    assert!(at("spawned_at") - at("accepted_at") >= chrono::Duration::milliseconds(RETRIEVAL_TIME_MS as i64));
    assert!(at("first_event_at") >= at("spawned_at"));
    assert_eq!(at("first_token_at"), at("first_event_at"));
}

#[test]
fn synchronous_turn_still_retrieves_before_dispatch() {
    let fixture = fixture("rag-inline", false, PLAIN_SNIPPET, || ());
    let response = send(&fixture, false);
    assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    assert!(fixture.executor.0.lock().unwrap()[0].contains(PLAIN_SNIPPET));
    assert!(turn(&fixture)["rag_ms"].as_u64().unwrap() >= RETRIEVAL_TIME_MS);
}

#[test]
fn stop_after_acceptance_skips_retrieval_and_the_provider() {
    let fixture = fixture("rag-stopped", true, PLAIN_SNIPPET, || {
        PROMPT_INTERRUPT.with_borrow(|signal| {
            signal.as_ref().unwrap().store(PROMPT_INTERRUPTED, Ordering::Release);
        });
    });
    send(&fixture, true);
    assert_eq!(fixture.retriever.calls.load(Ordering::Relaxed), 0);
    assert!(fixture.executor.0.lock().unwrap().is_empty());
    let turn = turn(&fixture);
    assert_eq!(turn["status"], "interrupted", "{turn}");
    for unmeasured in ["rag_ms", "spawned_at", "first_event_at", "first_token_at"] {
        assert_eq!(turn[unmeasured], Value::Null, "{unmeasured}");
    }
}

#[test]
fn accepted_claude_turn_runs_without_retrieved_ml_text() {
    const ML_SNIPPET: &str = "Qwen embeddings and LoRA fine-tuning of the reranker model";
    let fixture = fixture("rag-ml", true, ML_SNIPPET, || ());
    let response = send(&fixture, true);
    assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
    let prompts = fixture.executor.0.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].contains("Qwen"), "{}", prompts[0]);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!((&body["rag_trace"]["status"], &body["rag_trace"]["injected_bytes"]), (&json!("skipped"), &json!(0)));
    assert!(!body.to_string().contains("Qwen"), "{body}");
}

#[test]
fn text_over_the_argument_limit_is_left_out() {
    let retrieval = |snippet| Retrieval {
        stage: Arc::new(DynamicRagStage::with_static_policy(
            RagPolicyConfig { rag_auto_inject: true, ..Default::default() },
            Some(Arc::new(SlowRetriever {
                accepted: Arc::default(), needs_accept: false, calls: AtomicUsize::new(0), snippet,
            })),
        )),
        raw_prompt: PROMPT.into(),
        category: "general".into(),
        touched_paths: Vec::new(),
        project: None,
        mode: Some("engineer".into()),
        device_tier_override: None,
        auto_inject_override: None,
        has_inline_file_context: false,
    };
    let request = |handoff_bytes: usize| ResolvedPromptRequest {
        prompt: PROMPT.into(),
        provider: "claude".into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: vec![ChatMessage { verified_handoff: true, ..ChatMessage::assistant("h".repeat(handoff_bytes)) }],
        prompt_id: None,
        permission_mode: None,
        agy_mode: HeadlessMode::default(),
    };
    let limits = |cli_arguments| AdmittedLimits { cli_arguments, history_window: None, interactive_pin: false };
    // The largest handoff that still fits leaves no room for retrieved text.
    let largest = (0..MAX_CLI_ARGV_PROMPT_BYTES).rev()
        .find(|bytes| cli_command_spec::check_handoff_budget(&request(*bytes)).is_ok()).unwrap();

    let mut full = request(largest);
    let (trace, _) = retrieval(PLAIN_SNIPPET).run_accepted(&mut full, &mut None, &limits(true));
    assert_eq!(full, request(largest));
    assert_eq!((trace.rag_reason.as_str(), trace.rag_status.as_str(), trace.injected_bytes),
        ("dropped_argument_limit", "skipped", 0));

    // A provider that reads its prompt from stdin has no such limit.
    let (trace, _) = retrieval(PLAIN_SNIPPET).run_accepted(&mut full, &mut None, &limits(false));
    assert!(full.prompt.contains(PLAIN_SNIPPET) && trace.injected_bytes > 0);
}

use super::*;
use crate::{
    ad_hoc::{AdHocCreateRequest, AdHocStatus, AdHocStore},
    http::Snapshot,
    native_harness::ChatRole,
    web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, WebHostConfig,
        respond_api_prompt, respond_prompt_trace,
    },
};
use chrono::Utc;
use serde_json::json;

struct RecordingExecutor {
    recorded: Arc<StdMutex<Vec<ResolvedPromptRequest>>>,
}

impl RecordingExecutor {
    fn new() -> (Self, Arc<StdMutex<Vec<ResolvedPromptRequest>>>) {
        let recorded = Arc::new(StdMutex::new(Vec::new()));
        (
            Self {
                recorded: Arc::clone(&recorded),
            },
            recorded,
        )
    }
}

impl PromptExecutor for RecordingExecutor {
    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        Ok(PromptExecutionOutput {
            reply: "ok".to_owned(),
            provider: request.provider.clone(),
            model: request
                .model
                .clone()
                .unwrap_or_else(|| "qwen4-local".to_owned()),
            latency_ms: Some(7),
        })
    }
}

#[test]
fn post_api_prompt_and_adhoc_wire_pre_execution_rag_and_record_prompt_trace() {
    let (exec, recorded) = RecordingExecutor::new();
    let retriever = Arc::new(StubRetriever::with_hits(vec![RagHitItem {
        source: "symbol_index".to_owned(),
        path_or_id: "rust/crates/fw-daemon/src/http.rs".to_owned(),
        kind: "symbol".to_owned(),
        score: 4.2,
        snippet: "pub fn route_with_options_and_services(...)".to_owned(),
    }]));
    let stage = Arc::new(DynamicRagStage::with_static_policy(
        RagPolicyConfig::default(),
        Some(retriever),
    ));
    let web_host = WebHostConfig::new()
        .with_prompt_executor(Arc::new(exec))
        .with_dynamic_rag(stage);

    let status = json!({"meters": {"claude": {"weekly_pct": 10.0, "five_hour_pct": 5.0}}});
    let providers = json!({"providers": [{"id": "claude", "enabled": true}]});
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };

    // 1. POST /api/prompt injects RAG at user-turn tail, preserves system prefix in history, and records trace.
    let body = serde_json::to_vec(&json!({
        "prompt": "Fix the clippy warning in route_with_options_and_services",
        "provider": "qwen4",
        "model": "qwen4-local",
        "prompt_id": "trace_rag_1",
        "history": [
            {"role": "system", "content": "STATIC_SYSTEM_PROMPT_V1"}
        ]
    }))
    .expect("serialize");
    let resp = respond_api_prompt(None, &body, &snap, Some(&web_host), Utc::now());
    assert_eq!(resp.status, 200);
    let resp_json: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(resp_json["rag"]["rag_engine"], "symbol_ast");
    assert_eq!(resp_json["rag"]["rag_hits"], 1);
    assert_eq!(resp_json["rag"]["rag_status"], "ok");

    // Verify system prompt prefix untouched and user prompt has tail injection.
    {
        let calls = recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].history.len(), 1);
        assert_eq!(calls[0].history[0].role, ChatRole::System);
        assert_eq!(calls[0].history[0].content, "STATIC_SYSTEM_PROMPT_V1");
        assert!(
            calls[0]
                .prompt
                .starts_with("Fix the clippy warning in route_with_options_and_services")
        );
        assert!(calls[0].prompt.contains(RAG_TAIL_MARKER_BEGIN));
    }

    // Verify PromptTraceStore + GET /api/prompt/trace exposes {rag_engine, rag_hits, rag_latency_ms, rag_status}.
    let trace_resp = respond_prompt_trace(Some("id=trace_rag_1"), Some(&web_host));
    assert_eq!(trace_resp.status, 200);
    let trace_json: serde_json::Value =
        serde_json::from_slice(&trace_resp.body).expect("trace json");
    assert_eq!(trace_json["found"], true);
    assert_eq!(trace_json["rag_engine"], "symbol_ast");
    assert_eq!(trace_json["rag_hits"], 1);
    assert_eq!(trace_json["rag_status"], "ok");
    assert!(trace_json["rag_latency_ms"].is_u64());
    let events = trace_json["events"].as_array().expect("events");
    let rag_ev = events
        .iter()
        .find(|e| e["kind"] == RAG_TRACE_EVENT_KIND)
        .expect("rag trace event");
    assert_eq!(rag_ev["rag_engine"], "symbol_ast");
    assert_eq!(rag_ev["rag_hits"], 1);
    assert_eq!(rag_ev["rag_status"], "ok");

    // 2. Toggle off via rag_auto_inject: false -> zero injection, status = "disabled"
    let body_off = serde_json::to_vec(&json!({
        "prompt": "Fix the clippy warning in route_with_options_and_services",
        "provider": "qwen4",
        "model": "qwen4-local",
        "prompt_id": "trace_rag_off",
        "rag_auto_inject": false
    }))
    .expect("serialize");
    let resp_off = respond_api_prompt(None, &body_off, &snap, Some(&web_host), Utc::now());
    assert_eq!(resp_off.status, 200);
    let off_trace = web_host.prompt_trace_store.snapshot("trace_rag_off", None);
    let off_rag = off_trace.rag.expect("rag record");
    assert_eq!(off_rag.rag_engine, "none");
    assert_eq!(off_rag.rag_hits, 0);
    assert_eq!(off_rag.rag_status, "disabled");
    {
        let calls = recorded.lock().unwrap();
        assert!(
            calls[1]
                .prompt
                .starts_with("Fix the clippy warning in route_with_options_and_services")
        );
        assert!(calls[1].prompt.contains("Fleet Watch workspace"));
        assert!(!calls[1].prompt.contains(RAG_TAIL_MARKER_BEGIN));
    }

    // 3. POST /api/adhoc detached worker also runs pre-execution RAG stage & records trace.
    let adhoc_dir = crate::storage::tests::temp_root("fw-dyn-rag-adhoc");
    let adhoc_store = AdHocStore::new(&adhoc_dir);
    let rec = adhoc_store
        .spawn_detached(
            AdHocCreateRequest {
                prompt: "Refactor the clippy lint in http.rs".to_owned(),
                provider: Some("qwen4".to_owned()),
                model: Some("qwen4-local".to_owned()),
                effort: None,
                project: Some("fleet-watch".to_owned()),
                attachments: Vec::new(),
                touched_paths: vec!["rust/crates/fw-daemon/src/http.rs".to_owned()],
                prompt_id: Some("trace_adhoc_rag_1".to_owned()),
                rag_auto_inject: None,
                mode: Some("engineer".to_owned()),
                device_tier: None,
            },
            &snap,
            Some(&web_host),
            None,
            None,
            Utc::now(),
        )
        .expect("spawn adhoc");
    for _ in 0..80 {
        if adhoc_store.get(&rec.id).expect("get").status == AdHocStatus::Completed {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        adhoc_store.get(&rec.id).expect("get").status,
        AdHocStatus::Completed
    );
    let adhoc_trace = web_host
        .prompt_trace_store
        .snapshot("trace_adhoc_rag_1", None);
    let adhoc_rag = adhoc_trace.rag.expect("adhoc rag trace");
    assert_eq!(adhoc_rag.rag_engine, "symbol_ast");
    assert_eq!(adhoc_rag.rag_hits, 1);
    assert_eq!(adhoc_rag.rag_status, "ok");
    {
        let calls = recorded.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(
            calls[2]
                .prompt
                .starts_with("Refactor the clippy lint in http.rs")
        );
        assert!(calls[2].prompt.contains(RAG_TAIL_MARKER_BEGIN));
    }
}
